//! The in-memory reference ledger. It applies the same rules as [`super::db`]
//! with the same pure planning functions, and states every invariant of the
//! module documentation as [`Book::violations`]. The property tests run random
//! operation sequences through it (and, against a disposable PostgreSQL,
//! through the database implementation side by side).

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDateTime;

use super::{
    Applied, BucketChannel, BucketView, Channel, EntryType, LedgerError, Source, commit_bucket,
    in_deficit, keys, plan_repayment, plan_reservation, release_bucket,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub id: String,
    pub job_id: String,
    pub channel: Channel,
    pub pages: i64,
    pub committed: i64,
    pub released: i64,
    /// Bucket ids in spending order.
    pub split: Vec<String>,
    pub closed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub bucket: String,
    pub kind: EntryType,
    pub pages: i64,
    pub reservation: Option<String>,
    pub page_no: Option<i64>,
    pub reverses: Option<String>,
    pub key: String,
}

#[derive(Clone, Debug)]
pub struct Book {
    pub now: NaiveDateTime,
    pub overflow: bool,
    pub restricted: bool,
    pub buckets: Vec<BucketView>,
    /// (source, sourceRef) → bucket id.
    pub refs: BTreeMap<(Source, String), String>,
    pub reservations: BTreeMap<String, Reservation>,
    pub entries: Vec<Entry>,
    keys: HashMap<String, usize>,
    next: u64,
}

impl Book {
    pub fn new(now: NaiveDateTime) -> Self {
        Book {
            now,
            overflow: true,
            restricted: false,
            buckets: Vec::new(),
            refs: BTreeMap::new(),
            reservations: BTreeMap::new(),
            entries: Vec::new(),
            keys: HashMap::new(),
            next: 0,
        }
    }

    fn id(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }

    fn bucket_mut(&mut self, id: &str) -> &mut BucketView {
        self.buckets
            .iter_mut()
            .find(|bucket| bucket.id == id)
            .expect("known bucket")
    }

    pub fn bucket(&self, id: &str) -> Option<&BucketView> {
        self.buckets.iter().find(|bucket| bucket.id == id)
    }

    /// Appends an entry and applies its effect to the bucket.
    #[allow(clippy::too_many_arguments)]
    fn append(
        &mut self,
        bucket: &str,
        kind: EntryType,
        pages: i64,
        reservation: Option<&str>,
        page_no: Option<i64>,
        reverses: Option<&str>,
        key: String,
    ) -> String {
        let id = self.id("e");
        let (total, used, reserved) = kind.effect(pages);
        let target = self.bucket_mut(bucket);
        target.total += total;
        target.used += used;
        target.reserved += reserved;
        self.keys.insert(key.clone(), self.entries.len());
        self.entries.push(Entry {
            id: id.clone(),
            bucket: bucket.to_owned(),
            kind,
            pages,
            reservation: reservation.map(str::to_owned),
            page_no,
            reverses: reverses.map(str::to_owned),
            key,
        });
        id
    }

    /// Pages of an expired bucket that came back (a release or a refund)
    /// expire at once, so an expired bucket never has pages available.
    fn expire_returned(&mut self, bucket: &str, pages: i64, after_entry: &str) {
        if self.bucket(bucket).is_some_and(|b| b.expired) {
            self.append(
                bucket,
                EntryType::Expire,
                -pages,
                None,
                None,
                None,
                keys::expire_after(after_entry),
            );
        }
    }

    pub fn entry_by_key(&self, key: &str) -> Option<&Entry> {
        self.keys.get(key).map(|&index| &self.entries[index])
    }

    /// GRANT / TOPUP / TOPUP_BONUS / positive ADJUST into the bucket of
    /// `(source, source_ref)`, creating it on first use.
    #[allow(clippy::too_many_arguments)]
    pub fn credit(
        &mut self,
        source: Source,
        channel: BucketChannel,
        source_ref: &str,
        pages: i64,
        expires_at: Option<NaiveDateTime>,
        kind: EntryType,
        key: &str,
    ) -> Result<Applied<String>, LedgerError> {
        if !kind.is_credit() || pages <= 0 {
            return Err(LedgerError::Invalid(
                "a credit adds a positive number of pages",
            ));
        }
        if let Some(entry) = self.entry_by_key(key) {
            return Ok(Applied::Replayed(entry.bucket.clone()));
        }
        let bucket = match self.refs.get(&(source, source_ref.to_owned())) {
            Some(id) => id.clone(),
            None => {
                let id = self.id("b");
                self.buckets.push(BucketView {
                    id: id.clone(),
                    channel,
                    source,
                    total: 0,
                    used: 0,
                    reserved: 0,
                    expires_at,
                    expired: false,
                    created_at: self.now,
                });
                self.refs
                    .insert((source, source_ref.to_owned()), id.clone());
                id
            }
        };
        if self.bucket(&bucket).is_some_and(|b| b.expired) {
            return Err(LedgerError::Invalid("the bucket has expired"));
        }
        self.append(&bucket, kind, pages, None, None, None, key.to_owned());
        Ok(Applied::Applied(bucket))
    }

    /// A negative ADJUST: never below the pages used or held.
    pub fn debit(
        &mut self,
        bucket: &str,
        pages: i64,
        key: &str,
    ) -> Result<Applied<String>, LedgerError> {
        if pages <= 0 {
            return Err(LedgerError::Invalid(
                "a debit removes a positive number of pages",
            ));
        }
        if let Some(entry) = self.entry_by_key(key) {
            return Ok(Applied::Replayed(entry.id.clone()));
        }
        let available = self
            .bucket(bucket)
            .ok_or(LedgerError::NotFound)?
            .available();
        if available < pages {
            return Err(LedgerError::Insufficient {
                needed: pages,
                available,
            });
        }
        Ok(Applied::Applied(self.append(
            bucket,
            EntryType::Adjust,
            -pages,
            None,
            None,
            None,
            key.to_owned(),
        )))
    }

    /// REVERSAL: a refund or chargeback takes `pages` back from a paid
    /// bucket (top-up or plan period), even pages it has already used; any
    /// deficit is repaid from top-up pages at once, and what remains
    /// restricts the account.
    pub fn reverse(
        &mut self,
        bucket: &str,
        pages: i64,
        key: &str,
    ) -> Result<Applied<String>, LedgerError> {
        if pages <= 0 {
            return Err(LedgerError::Invalid(
                "a reversal takes back a positive number of pages",
            ));
        }
        if let Some(entry) = self.entry_by_key(key) {
            return Ok(Applied::Replayed(entry.id.clone()));
        }
        let target = self.bucket(bucket).ok_or(LedgerError::NotFound)?;
        if !target.source.reversible() {
            return Err(LedgerError::Invalid("only paid pages are reversed"));
        }
        if target.total < pages {
            return Err(LedgerError::Invalid(
                "a reversal takes back at most what the bucket holds",
            ));
        }
        let id = self.append(
            bucket,
            EntryType::Reversal,
            -pages,
            None,
            None,
            None,
            key.to_owned(),
        );
        self.repay_deficits(key);
        Ok(Applied::Applied(id))
    }

    /// Moves available top-up pages into paid buckets in deficit
    /// ([`plan_repayment`]) as a pair of ADJUST entries, and restricts the
    /// account while any deficit remains. Returns the pages moved.
    pub fn repay_deficits(&mut self, trigger: &str) -> i64 {
        let mut moved = 0;
        for repayment in plan_repayment(&self.buckets, self.now) {
            self.append(
                &repayment.from,
                EntryType::Adjust,
                -repayment.pages,
                None,
                None,
                None,
                keys::repay(trigger, &repayment.from, &repayment.to, "out"),
            );
            self.append(
                &repayment.to,
                EntryType::Adjust,
                repayment.pages,
                None,
                None,
                None,
                keys::repay(trigger, &repayment.from, &repayment.to, "in"),
            );
            moved += repayment.pages;
        }
        self.restricted = self.buckets.iter().any(in_deficit);
        moved
    }

    pub fn reservation_for(&self, job: &str) -> Option<&Reservation> {
        self.reservations
            .values()
            .find(|reservation| reservation.job_id == job)
    }

    pub fn reserve(
        &mut self,
        job: &str,
        channel: Channel,
        pages: i64,
    ) -> Result<Applied<String>, LedgerError> {
        if let Some(existing) = self.reservation_for(job) {
            return Ok(Applied::Replayed(existing.id.clone()));
        }
        if self.restricted {
            return Err(LedgerError::Restricted);
        }
        let plan = plan_reservation(&self.buckets, channel, self.overflow, pages, self.now)
            .map_err(|short| LedgerError::Insufficient {
                needed: short.needed,
                available: short.available,
            })?;
        let id = self.id("r");
        for allocation in &plan {
            self.append(
                &allocation.bucket_id,
                EntryType::Reserve,
                allocation.pages,
                Some(&id),
                None,
                None,
                keys::reserve(&id, &allocation.bucket_id),
            );
        }
        self.reservations.insert(
            id.clone(),
            Reservation {
                id: id.clone(),
                job_id: job.to_owned(),
                channel,
                pages,
                committed: 0,
                released: 0,
                split: plan
                    .into_iter()
                    .map(|allocation| allocation.bucket_id)
                    .collect(),
                closed: false,
            },
        );
        Ok(Applied::Applied(id))
    }

    /// Open pages of a reservation in one bucket, from the entries.
    pub fn open(&self, reservation: &str, bucket: &str) -> i64 {
        self.entries
            .iter()
            .filter(|entry| {
                entry.reservation.as_deref() == Some(reservation) && entry.bucket == bucket
            })
            .map(|entry| match entry.kind {
                EntryType::Reserve => entry.pages,
                EntryType::Commit | EntryType::Release => -entry.pages,
                _ => 0,
            })
            .sum()
    }

    fn settle(
        &mut self,
        reservation: &str,
        page_no: i64,
        kind: EntryType,
    ) -> Result<Applied<String>, LedgerError> {
        let key = keys::settle(reservation, page_no);
        if let Some(entry) = self.entry_by_key(&key) {
            return if entry.kind == kind {
                Ok(Applied::Replayed(entry.id.clone()))
            } else {
                Err(LedgerError::AlreadySettled(entry.kind))
            };
        }
        let held = self
            .reservations
            .get(reservation)
            .ok_or(LedgerError::NotFound)?
            .clone();
        if held.closed {
            return Err(LedgerError::ReservationClosed);
        }
        if page_no < 1 || page_no > held.pages {
            return Err(LedgerError::PageOutOfRange(page_no));
        }
        let open = |bucket: &str| self.open(reservation, bucket);
        let bucket = match kind {
            EntryType::Commit => commit_bucket(&held.split, &open),
            _ => release_bucket(&held.split, &open),
        }
        .cloned()
        .ok_or(LedgerError::Invalid("no open page left in the reservation"))?;
        let id = self.append(
            &bucket,
            kind,
            1,
            Some(reservation),
            Some(page_no),
            None,
            key,
        );
        let target = self
            .reservations
            .get_mut(reservation)
            .expect("known reservation");
        if kind == EntryType::Commit {
            target.committed += 1;
        } else {
            target.released += 1;
            self.expire_returned(&bucket, 1, &id);
        }
        Ok(Applied::Applied(id))
    }

    pub fn commit(
        &mut self,
        reservation: &str,
        page_no: i64,
    ) -> Result<Applied<String>, LedgerError> {
        self.settle(reservation, page_no, EntryType::Commit)
    }

    pub fn release(
        &mut self,
        reservation: &str,
        page_no: i64,
    ) -> Result<Applied<String>, LedgerError> {
        self.settle(reservation, page_no, EntryType::Release)
    }

    /// Releases every open page and closes the reservation. Idempotent.
    pub fn release_rest(&mut self, reservation: &str) -> Result<i64, LedgerError> {
        let held = self
            .reservations
            .get(reservation)
            .ok_or(LedgerError::NotFound)?
            .clone();
        if held.closed {
            return Ok(0);
        }
        let mut released = 0;
        for bucket in &held.split {
            let open = self.open(reservation, bucket);
            if open > 0 {
                let id = self.append(
                    bucket,
                    EntryType::Release,
                    open,
                    Some(reservation),
                    None,
                    None,
                    keys::release_rest(reservation, bucket),
                );
                self.expire_returned(bucket, open, &id);
                released += open;
            }
        }
        let target = self
            .reservations
            .get_mut(reservation)
            .expect("known reservation");
        target.released += released;
        target.closed = true;
        Ok(released)
    }

    /// Reverses one COMMIT entry exactly: its page goes back to its bucket.
    pub fn refund(&mut self, commit_entry: &str) -> Result<Applied<String>, LedgerError> {
        let key = keys::refund(commit_entry);
        if let Some(entry) = self.entry_by_key(&key) {
            return Ok(Applied::Replayed(entry.id.clone()));
        }
        let commit = self
            .entries
            .iter()
            .find(|entry| entry.id == commit_entry)
            .ok_or(LedgerError::NotFound)?
            .clone();
        if commit.kind != EntryType::Commit {
            return Err(LedgerError::Invalid("only a commit can be refunded"));
        }
        let id = self.append(
            &commit.bucket,
            EntryType::Refund,
            commit.pages,
            commit.reservation.as_deref(),
            commit.page_no,
            Some(commit_entry),
            key,
        );
        self.expire_returned(&commit.bucket, commit.pages, &id);
        Ok(Applied::Applied(id))
    }

    /// Expires every bucket whose time has come; returns how many.
    pub fn expire_due(&mut self) -> usize {
        let due: Vec<String> = self
            .buckets
            .iter()
            .filter(|bucket| !bucket.expired && bucket.expires_at.is_some_and(|at| at <= self.now))
            .map(|bucket| bucket.id.clone())
            .collect();
        for id in &due {
            let available = self.bucket(id).expect("due bucket").available();
            if available > 0 {
                self.append(
                    id,
                    EntryType::Expire,
                    -available,
                    None,
                    None,
                    None,
                    keys::expire_bucket(id),
                );
            }
            self.bucket_mut(id).expired = true;
        }
        due.len()
    }

    /// Every broken invariant (module documentation, 1–6); empty when sound.
    pub fn violations(&self) -> Vec<String> {
        let mut out = Vec::new();
        for bucket in &self.buckets {
            let (mut total, mut used, mut reserved) = (0, 0, 0);
            for entry in self
                .entries
                .iter()
                .filter(|entry| entry.bucket == bucket.id)
            {
                let (t, u, r) = entry.kind.effect(entry.pages);
                total += t;
                used += u;
                reserved += r;
            }
            if (total, used, reserved) != (bucket.total, bucket.used, bucket.reserved) {
                out.push(format!(
                    "bucket {}: counters {:?} != ledger {:?}",
                    bucket.id,
                    (bucket.total, bucket.used, bucket.reserved),
                    (total, used, reserved)
                ));
            }
            // A reversed top-up bucket may hold a deficit (invariant 1's
            // exception) of at most what reversals took, and only while the
            // account is restricted.
            let reversed: i64 = self
                .entries
                .iter()
                .filter(|e| e.bucket == bucket.id && e.kind == EntryType::Reversal)
                .map(|e| -e.pages)
                .sum();
            if bucket.used < 0
                || bucket.reserved < 0
                || bucket.total < 0
                || bucket.used + bucket.reserved > bucket.total + reversed
                || (reversed > 0 && !bucket.source.reversible())
            {
                out.push(format!(
                    "bucket {}: used {} reserved {} total {}",
                    bucket.id, bucket.used, bucket.reserved, bucket.total
                ));
            }
            if in_deficit(bucket) && !self.restricted {
                out.push(format!(
                    "bucket {}: a deficit of {} on an unrestricted account",
                    bucket.id,
                    -bucket.available()
                ));
            }
            if bucket.expired
                && (bucket.available() > 0 || (bucket.available() < 0 && !in_deficit(bucket)))
            {
                out.push(format!(
                    "bucket {}: expired with {} available",
                    bucket.id,
                    bucket.available()
                ));
            }
        }
        for reservation in self.reservations.values() {
            let reserved: i64 = self
                .entries
                .iter()
                .filter(|e| {
                    e.reservation.as_deref() == Some(&reservation.id)
                        && e.kind == EntryType::Reserve
                })
                .map(|e| e.pages)
                .sum();
            let committed: i64 = self
                .entries
                .iter()
                .filter(|e| {
                    e.reservation.as_deref() == Some(&reservation.id) && e.kind == EntryType::Commit
                })
                .map(|e| e.pages)
                .sum();
            let released: i64 = self
                .entries
                .iter()
                .filter(|e| {
                    e.reservation.as_deref() == Some(&reservation.id)
                        && e.kind == EntryType::Release
                })
                .map(|e| e.pages)
                .sum();
            if reserved != reservation.pages
                || committed != reservation.committed
                || released != reservation.released
            {
                out.push(format!(
                    "reservation {}: counters disagree with the ledger",
                    reservation.id
                ));
            }
            if reservation.committed + reservation.released > reservation.pages {
                out.push(format!(
                    "reservation {}: settled more than it held",
                    reservation.id
                ));
            }
            let open: i64 = reservation
                .split
                .iter()
                .map(|bucket| self.open(&reservation.id, bucket))
                .sum();
            if open != reservation.pages - reservation.committed - reservation.released || open < 0
            {
                out.push(format!(
                    "reservation {}: open pages {open} do not add up",
                    reservation.id
                ));
            }
            if reservation.closed && open != 0 {
                out.push(format!(
                    "reservation {}: closed with {open} open pages",
                    reservation.id
                ));
            }
        }
        let mut settled: HashMap<(String, i64), usize> = HashMap::new();
        let mut refunded: HashMap<String, usize> = HashMap::new();
        for entry in &self.entries {
            if matches!(entry.kind, EntryType::Commit | EntryType::Release)
                && let (Some(reservation), Some(page)) = (&entry.reservation, entry.page_no)
            {
                *settled.entry((reservation.clone(), page)).or_default() += 1;
            }
            if entry.kind == EntryType::Refund {
                let Some(commit) = entry
                    .reverses
                    .as_ref()
                    .and_then(|id| self.entries.iter().find(|e| &e.id == id))
                else {
                    out.push(format!("refund {} reverses no commit", entry.id));
                    continue;
                };
                if commit.kind != EntryType::Commit
                    || commit.bucket != entry.bucket
                    || commit.pages != entry.pages
                {
                    out.push(format!("refund {} does not mirror its commit", entry.id));
                }
                *refunded.entry(commit.id.clone()).or_default() += 1;
            }
        }
        out.extend(
            settled
                .into_iter()
                .filter(|(_, n)| *n > 1)
                .map(|((r, p), n)| format!("page {p} of {r} settled {n} times")),
        );
        out.extend(
            refunded
                .into_iter()
                .filter(|(_, n)| *n > 1)
                .map(|(c, n)| format!("commit {c} refunded {n} times")),
        );
        out
    }
}

/// Seeded random operation sequences: the same seed gives the same ops, so a
/// failure names its seed and replays exactly.
pub mod ops {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    use super::super::{BucketChannel, Channel, EntryType, Source};

    #[derive(Clone, Debug)]
    pub enum Op {
        Credit {
            source: Source,
            channel: BucketChannel,
            source_ref: String,
            pages: i64,
            expires_in_hours: Option<i64>,
            kind: EntryType,
        },
        Debit {
            bucket_index: usize,
            pages: i64,
        },
        Reserve {
            job: String,
            channel: Channel,
            pages: i64,
        },
        Commit {
            job: String,
            page_no: i64,
        },
        Release {
            job: String,
            page_no: i64,
        },
        ReleaseRest {
            job: String,
        },
        Refund {
            job: String,
            page_no: i64,
        },
        Tick {
            hours: i64,
        },
        ExpireDue,
        Overflow(bool),
    }

    /// One of the jobs reserved so far (or one that does not exist yet).
    fn pick(rng: &mut StdRng, jobs: usize) -> String {
        format!("job{}", rng.gen_range(1..=jobs.max(1)))
    }

    pub fn generate(seed: u64, length: usize) -> Vec<Op> {
        let mut rng = StdRng::seed_from_u64(seed);
        let mut ops = Vec::with_capacity(length);
        let mut jobs = 0usize;
        let mut topups = 0usize;
        for _ in 0..length {
            let roll = rng.gen_range(0..100);
            let op = match roll {
                0..=11 => {
                    let (source, channel, kind) = match rng.gen_range(0..5) {
                        0 => (Source::FreeApi, BucketChannel::Api, EntryType::Grant),
                        1 => (
                            Source::FreeBrowser,
                            BucketChannel::Browser,
                            EntryType::Grant,
                        ),
                        2 => (Source::Plan, BucketChannel::Browser, EntryType::Grant),
                        3 => (Source::Topup, BucketChannel::Both, EntryType::Topup),
                        _ => (
                            Source::TopupBonus,
                            BucketChannel::Both,
                            EntryType::TopupBonus,
                        ),
                    };
                    topups += 1;
                    let source_ref = if matches!(source, Source::FreeApi | Source::FreeBrowser) {
                        "free".to_owned()
                    } else {
                        format!("ref{}", topups % 4)
                    };
                    let expires_in_hours = (source == Source::Plan).then(|| rng.gen_range(1..48));
                    Op::Credit {
                        source,
                        channel,
                        source_ref,
                        pages: rng.gen_range(1..40),
                        expires_in_hours,
                        kind,
                    }
                }
                12..=14 => Op::Debit {
                    bucket_index: rng.gen_range(0..8),
                    pages: rng.gen_range(1..10),
                },
                15..=34 => {
                    jobs += 1;
                    let channel = if rng.gen_bool(0.5) {
                        Channel::Api
                    } else {
                        Channel::Browser
                    };
                    // Every few jobs reuse an earlier job id: reserve must be idempotent per job.
                    let job = if jobs > 2 && rng.gen_bool(0.1) {
                        format!("job{}", rng.gen_range(1..jobs))
                    } else {
                        format!("job{jobs}")
                    };
                    Op::Reserve {
                        job,
                        channel,
                        pages: rng.gen_range(1..25),
                    }
                }
                35..=59 => Op::Commit {
                    job: pick(&mut rng, jobs),
                    page_no: rng.gen_range(0..27),
                },
                60..=74 => Op::Release {
                    job: pick(&mut rng, jobs),
                    page_no: rng.gen_range(0..27),
                },
                75..=81 => Op::ReleaseRest {
                    job: pick(&mut rng, jobs),
                },
                82..=89 => Op::Refund {
                    job: pick(&mut rng, jobs),
                    page_no: rng.gen_range(1..27),
                },
                90..=95 => Op::Tick {
                    hours: rng.gen_range(1..12),
                },
                96..=97 => Op::ExpireDue,
                _ => Op::Overflow(rng.gen_bool(0.5)),
            };
            ops.push(op);
        }
        ops
    }
}

#[cfg(test)]
mod tests {
    use super::ops::{Op, generate};
    use super::*;

    fn start() -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 10, 30)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
    }

    /// Applies one generated op to the model; the result is only checked for
    /// the invariants (refusals are legitimate outcomes).
    pub(crate) fn apply(book: &mut Book, op: &Op, step: usize) {
        book.now += chrono::Duration::seconds(1);
        let job_id = |book: &Book, job: &str| book.reservation_for(job).map(|r| r.id.clone());
        match op {
            Op::Credit {
                source,
                channel,
                source_ref,
                pages,
                expires_in_hours,
                kind,
            } => {
                let expires = expires_in_hours.map(|h| book.now + chrono::Duration::hours(h));
                let _ = book.credit(
                    *source,
                    *channel,
                    source_ref,
                    *pages,
                    expires,
                    *kind,
                    &format!("credit:{step}"),
                );
            }
            Op::Debit {
                bucket_index,
                pages,
            } => {
                if let Some(bucket) = book.buckets.get(*bucket_index).map(|b| b.id.clone()) {
                    let _ = book.debit(&bucket, *pages, &format!("debit:{step}"));
                }
            }
            Op::Reserve {
                job,
                channel,
                pages,
            } => {
                let _ = book.reserve(job, *channel, *pages);
            }
            Op::Commit { job, page_no } => {
                if let Some(id) = job_id(book, job) {
                    let _ = book.commit(&id, *page_no);
                }
            }
            Op::Release { job, page_no } => {
                if let Some(id) = job_id(book, job) {
                    let _ = book.release(&id, *page_no);
                }
            }
            Op::ReleaseRest { job } => {
                if let Some(id) = job_id(book, job) {
                    let _ = book.release_rest(&id);
                }
            }
            Op::Refund { job, page_no } => {
                if let Some(id) = job_id(book, job)
                    && let Some(entry) = book
                        .entry_by_key(&keys::settle(&id, *page_no))
                        .map(|e| e.id.clone())
                {
                    let _ = book.refund(&entry);
                }
            }
            Op::Tick { hours } => book.now += chrono::Duration::hours(*hours),
            Op::ExpireDue => {
                book.expire_due();
            }
            Op::Overflow(on) => book.overflow = *on,
        }
    }

    #[test]
    fn random_sequences_keep_every_invariant() {
        for seed in 0..400u64 {
            let mut book = Book::new(start());
            for (step, op) in generate(seed, 250).iter().enumerate() {
                apply(&mut book, op, step);
                let broken = book.violations();
                assert!(
                    broken.is_empty(),
                    "seed {seed} step {step} {op:?}: {broken:?}"
                );
            }
            // Finishing every job leaves nothing reserved.
            let ids: Vec<String> = book.reservations.keys().cloned().collect();
            for id in ids {
                book.release_rest(&id).unwrap();
            }
            assert!(
                book.buckets.iter().all(|bucket| bucket.reserved == 0),
                "seed {seed}"
            );
            assert!(book.violations().is_empty(), "seed {seed}");
        }
    }

    #[test]
    fn a_page_settles_once_and_a_commit_refunds_once() {
        let mut book = Book::new(start());
        book.credit(
            Source::FreeApi,
            BucketChannel::Api,
            "free",
            10,
            None,
            EntryType::Grant,
            "g",
        )
        .unwrap();
        let reservation = book.reserve("job", Channel::Api, 3).unwrap().into_value();
        assert!(book.commit(&reservation, 1).unwrap().applied());
        assert!(
            !book.commit(&reservation, 1).unwrap().applied(),
            "a retried commit is a replay"
        );
        assert!(matches!(
            book.release(&reservation, 1),
            Err(LedgerError::AlreadySettled(EntryType::Commit))
        ));
        assert!(book.release(&reservation, 2).unwrap().applied());
        assert!(matches!(
            book.commit(&reservation, 2),
            Err(LedgerError::AlreadySettled(EntryType::Release))
        ));
        assert!(matches!(
            book.commit(&reservation, 4),
            Err(LedgerError::PageOutOfRange(4))
        ));
        assert_eq!(book.release_rest(&reservation).unwrap(), 1);
        assert!(matches!(
            book.commit(&reservation, 3),
            Err(LedgerError::ReservationClosed)
        ));
        let commit = book
            .entry_by_key(&keys::settle(&reservation, 1))
            .unwrap()
            .id
            .clone();
        assert!(book.refund(&commit).unwrap().applied());
        assert!(!book.refund(&commit).unwrap().applied());
        let bucket = &book.buckets[0];
        assert_eq!((bucket.total, bucket.used, bucket.reserved), (10, 0, 0));
        assert!(book.violations().is_empty());
    }

    #[test]
    fn reserving_more_than_the_channel_has_draws_nothing() {
        let mut book = Book::new(start());
        book.credit(
            Source::FreeBrowser,
            BucketChannel::Browser,
            "free",
            5,
            None,
            EntryType::Grant,
            "g",
        )
        .unwrap();
        assert!(matches!(
            book.reserve("job", Channel::Api, 1),
            Err(LedgerError::Insufficient {
                needed: 1,
                available: 0
            })
        ));
        assert!(matches!(
            book.reserve("job", Channel::Browser, 6),
            Err(LedgerError::Insufficient {
                needed: 6,
                available: 5
            })
        ));
        assert_eq!(book.buckets[0].reserved, 0);
        assert!(
            book.entries
                .iter()
                .all(|entry| entry.kind == EntryType::Grant)
        );
    }

    #[test]
    fn pages_held_when_a_plan_expires_may_still_be_charged_and_otherwise_expire() {
        let mut book = Book::new(start());
        let expires = book.now + chrono::Duration::hours(1);
        book.credit(
            Source::Plan,
            BucketChannel::Browser,
            "period1",
            10,
            Some(expires),
            EntryType::Grant,
            "g",
        )
        .unwrap();
        let reservation = book
            .reserve("job", Channel::Browser, 4)
            .unwrap()
            .into_value();
        book.now += chrono::Duration::hours(2);
        assert_eq!(book.expire_due(), 1);
        let plan = book.buckets[0].clone();
        assert_eq!(
            (plan.total, plan.used, plan.reserved, plan.available()),
            (4, 0, 4, 0)
        );
        book.commit(&reservation, 1).unwrap();
        book.release(&reservation, 2).unwrap();
        book.release_rest(&reservation).unwrap();
        let plan = book.buckets[0].clone();
        assert_eq!(
            (plan.total, plan.used, plan.reserved, plan.available()),
            (1, 1, 0, 0)
        );
        assert!(book.violations().is_empty());
    }

    #[test]
    fn a_reversal_of_used_pages_restricts_until_the_next_top_up_repays_it() {
        let mut book = Book::new(start());
        let topup = |book: &mut Book, reference: &str, source: Source, pages: i64| {
            book.credit(
                source,
                BucketChannel::Both,
                reference,
                pages,
                None,
                if source == Source::Topup {
                    EntryType::Topup
                } else {
                    EntryType::TopupBonus
                },
                &format!("{reference}:{}", source.as_str()),
            )
            .unwrap()
            .into_value()
        };
        let base = topup(&mut book, "t1", Source::Topup, 3_000);
        let reservation = book
            .reserve("job", Channel::Api, 2_000)
            .unwrap()
            .into_value();
        for page in 1..=2_000 {
            book.commit(&reservation, page).unwrap();
        }
        book.release_rest(&reservation).unwrap();
        // A chargeback takes back all 3,000 pages; 2,000 were already used.
        assert!(
            book.reverse(&base, 3_000, "chargeback:t1")
                .unwrap()
                .applied()
        );
        assert!(
            !book
                .reverse(&base, 3_000, "chargeback:t1")
                .unwrap()
                .applied()
        );
        assert_eq!(book.bucket(&base).unwrap().available(), -2_000);
        assert!(book.restricted && book.violations().is_empty());
        assert!(matches!(
            book.reserve("next", Channel::Api, 1),
            Err(LedgerError::Restricted)
        ));
        // The next top-up repays the deficit first; 1,000 pages are left over.
        let fresh = topup(&mut book, "t2", Source::Topup, 3_000);
        assert_eq!(book.repay_deficits("topup:t2"), 2_000);
        assert_eq!(book.bucket(&base).unwrap().available(), 0);
        assert_eq!(book.bucket(&fresh).unwrap().available(), 1_000);
        assert!(!book.restricted && book.violations().is_empty());
        // Only top-up pages are ever reversed.
        let free = book
            .credit(
                Source::FreeApi,
                BucketChannel::Api,
                "free",
                10,
                None,
                EntryType::Grant,
                "g",
            )
            .unwrap()
            .into_value();
        assert!(book.reverse(&free, 1, "r").is_err());
    }
}
