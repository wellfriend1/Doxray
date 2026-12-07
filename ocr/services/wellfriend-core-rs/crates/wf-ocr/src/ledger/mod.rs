//! The page ledger (architecture §3): buckets of pages, an append-only ledger
//! and per-job reservations.
//!
//! ```text
//! job admitted ──► reserve(N)    available → reserved   (before any engine work)
//! page done    ──► commit(1)     reserved  → used       (idempotent per page)
//! page blank / duplicate / failed / canceled ──► release(1)   reserved → available
//! job finished ──► release_rest  every open page back; the reservation closes
//! refund(commit)                 used → available       (exactly the bucket it was charged to)
//! expire(bucket)                 available → gone        (EXPIRE, negative)
//! reverse(paid bucket)           total → taken back      (REVERSAL, negative: a refund or chargeback of a top-up or plan payment)
//! ```
//!
//! Effects on a bucket (`pages` of the entry):
//!
//! | type | total | used | reserved |
//! |---|---|---|---|
//! | GRANT, TOPUP, TOPUP_BONUS | +n | | |
//! | ADJUST | ±n | | |
//! | EXPIRE, REVERSAL | −n (stored negative) | | |
//! | RESERVE | | | +n |
//! | COMMIT | | +n | −n |
//! | RELEASE | | | −n |
//! | REFUND | | −n | |
//!
//! Invariants, kept by every operation and checked by [`model::Book::violations`]
//! and [`db::reconcile`]:
//!
//! 1. per bucket `0 ≤ used`, `0 ≤ reserved`, `used + reserved ≤ total` (also a
//!    database CHECK). The one exception is a paid bucket (top-up or plan
//!    period) after a REVERSAL took back pages it had already used
//!    (architecture §3.7): its available count is negative (by at most the
//!    pages reversed, `pagesReversed` in the CHECK), the account is
//!    restricted, and the deficit is repaid from top-up pages first
//!    ([`plan_repayment`]);
//! 2. each bucket's counters equal the sums of its entries (table above);
//! 3. a reservation's committed + released pages never exceed its pages, and a
//!    closed reservation holds nothing;
//! 4. a page of a reservation is settled once — committed or released, never
//!    both, never twice (unique `settle:{reservation}:{page}` key);
//! 5. a commit is refunded at most once, to the bucket it was charged to;
//! 6. an expired bucket has nothing available.
//!
//! The spending order and the choice of bucket for each settlement are pure
//! functions ([`plan_reservation`], [`commit_bucket`], [`release_bucket`])
//! shared by the database implementation ([`db`]) and the in-memory reference
//! model ([`model`]), which the property tests run side by side.

pub mod db;
pub mod model;

use chrono::NaiveDateTime;

/// The once-per-person free grant (architecture §3.1).
pub const FREE_API_PAGES: i64 = 1_000;
pub const FREE_BROWSER_PAGES: i64 = 2_000;

/// The channel a job is submitted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Channel {
    Api,
    Browser,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Api => "api",
            Channel::Browser => "browser",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "api" => Some(Channel::Api),
            "browser" => Some(Channel::Browser),
            _ => None,
        }
    }
}

/// Which channels a bucket can pay for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BucketChannel {
    Api,
    Browser,
    Both,
}

impl BucketChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            BucketChannel::Api => "api",
            BucketChannel::Browser => "browser",
            BucketChannel::Both => "both",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "api" => Some(BucketChannel::Api),
            "browser" => Some(BucketChannel::Browser),
            "both" => Some(BucketChannel::Both),
            _ => None,
        }
    }
}

/// Where a bucket's pages came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    FreeApi,
    FreeBrowser,
    Plan,
    Topup,
    TopupBonus,
    Adjustment,
}

impl Source {
    pub const ALL: [Source; 6] = [
        Source::FreeApi,
        Source::FreeBrowser,
        Source::Plan,
        Source::Topup,
        Source::TopupBonus,
        Source::Adjustment,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Source::FreeApi => "free_api",
            Source::FreeBrowser => "free_browser",
            Source::Plan => "plan",
            Source::Topup => "topup",
            Source::TopupBonus => "topup_bonus",
            Source::Adjustment => "adjustment",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Source::ALL
            .into_iter()
            .find(|source| source.as_str() == value)
    }

    /// Among buckets with the same expiry: plan, then free, then adjustments,
    /// then purchased pages (architecture §3.2).
    pub fn priority(self) -> u8 {
        match self {
            Source::Plan => 0,
            Source::FreeApi | Source::FreeBrowser => 1,
            Source::Adjustment => 2,
            Source::Topup | Source::TopupBonus => 3,
        }
    }

    /// The paid sources (a confirmed top-up or plan): the paid rate-limit tier.
    pub fn paid(self) -> bool {
        matches!(self, Source::Plan | Source::Topup | Source::TopupBonus)
    }

    /// Purchased top-up pages: the only buckets that repay a deficit.
    pub fn top_up(self) -> bool {
        matches!(self, Source::Topup | Source::TopupBonus)
    }

    /// Paid pages a refund or chargeback takes back (REVERSAL): top-up pages
    /// and a plan period's pages. Only these buckets may run a deficit.
    pub fn reversible(self) -> bool {
        self.paid()
    }
}

/// Ledger entry types (append-only).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntryType {
    Grant,
    Reserve,
    Commit,
    Release,
    Topup,
    TopupBonus,
    Refund,
    Expire,
    Adjust,
    /// A refund or chargeback of a top-up takes its pages back (negative).
    Reversal,
}

impl EntryType {
    pub const ALL: [EntryType; 10] = [
        EntryType::Grant,
        EntryType::Reserve,
        EntryType::Commit,
        EntryType::Release,
        EntryType::Topup,
        EntryType::TopupBonus,
        EntryType::Refund,
        EntryType::Expire,
        EntryType::Adjust,
        EntryType::Reversal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            EntryType::Grant => "GRANT",
            EntryType::Reserve => "RESERVE",
            EntryType::Commit => "COMMIT",
            EntryType::Release => "RELEASE",
            EntryType::Topup => "TOPUP",
            EntryType::TopupBonus => "TOPUP_BONUS",
            EntryType::Refund => "REFUND",
            EntryType::Expire => "EXPIRE",
            EntryType::Adjust => "ADJUST",
            EntryType::Reversal => "REVERSAL",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        EntryType::ALL
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }

    /// The entry's effect on (total, used, reserved) for `pages`.
    pub fn effect(self, pages: i64) -> (i64, i64, i64) {
        match self {
            EntryType::Grant
            | EntryType::Topup
            | EntryType::TopupBonus
            | EntryType::Adjust
            | EntryType::Expire
            | EntryType::Reversal => (pages, 0, 0),
            EntryType::Reserve => (0, 0, pages),
            EntryType::Commit => (0, pages, -pages),
            EntryType::Release => (0, 0, -pages),
            EntryType::Refund => (0, -pages, 0),
        }
    }

    /// Entries that add pages to a bucket.
    pub fn is_credit(self) -> bool {
        matches!(
            self,
            EntryType::Grant | EntryType::Topup | EntryType::TopupBonus | EntryType::Adjust
        )
    }
}

/// A bucket as the spending plan sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketView {
    pub id: String,
    pub channel: BucketChannel,
    pub source: Source,
    pub total: i64,
    pub used: i64,
    pub reserved: i64,
    pub expires_at: Option<NaiveDateTime>,
    pub expired: bool,
    pub created_at: NaiveDateTime,
}

impl BucketView {
    pub fn available(&self) -> i64 {
        self.total - self.used - self.reserved
    }

    /// Whether this bucket can pay for a job on `channel` at `now`.
    pub fn eligible(&self, channel: Channel, overflow: bool, now: NaiveDateTime) -> bool {
        if self.expired || self.expires_at.is_some_and(|at| at <= now) {
            return false;
        }
        match (channel, self.channel) {
            (Channel::Api, BucketChannel::Api | BucketChannel::Both) => true,
            (Channel::Browser, BucketChannel::Browser) => true,
            (Channel::Browser, BucketChannel::Both) => overflow,
            _ => false,
        }
    }
}

/// Pages drawn from one bucket by a reservation.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Allocation {
    #[serde(rename = "bucketId")]
    pub bucket_id: String,
    pub source: String,
    pub pages: i64,
}

/// The eligible buckets in spending order: soonest expiry first (pages that
/// expire are spent before pages that never do), then [`Source::priority`],
/// then oldest first.
pub fn spending_order(
    buckets: &[BucketView],
    channel: Channel,
    overflow: bool,
    now: NaiveDateTime,
) -> Vec<&BucketView> {
    let mut eligible: Vec<&BucketView> = buckets
        .iter()
        .filter(|bucket| bucket.eligible(channel, overflow, now) && bucket.available() > 0)
        .collect();
    eligible.sort_by(|a, b| {
        (
            a.expires_at.is_none(),
            a.expires_at,
            a.source.priority(),
            a.created_at,
            &a.id,
        )
            .cmp(&(
                b.expires_at.is_none(),
                b.expires_at,
                b.source.priority(),
                b.created_at,
                &b.id,
            ))
    });
    eligible
}

/// Pages a job on `channel` could reserve now.
pub fn available_for(
    buckets: &[BucketView],
    channel: Channel,
    overflow: bool,
    now: NaiveDateTime,
) -> i64 {
    spending_order(buckets, channel, overflow, now)
        .iter()
        .map(|bucket| bucket.available())
        .sum()
}

/// `insufficient_pages`: what the job needs and what the channel has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortfall {
    pub needed: i64,
    pub available: i64,
}

/// Which buckets pay for `pages` pages. Nothing is drawn unless all of it fits.
pub fn plan_reservation(
    buckets: &[BucketView],
    channel: Channel,
    overflow: bool,
    pages: i64,
    now: NaiveDateTime,
) -> Result<Vec<Allocation>, Shortfall> {
    let order = spending_order(buckets, channel, overflow, now);
    let available: i64 = order.iter().map(|bucket| bucket.available()).sum();
    if pages <= 0 || available < pages {
        return Err(Shortfall {
            needed: pages,
            available,
        });
    }
    let mut left = pages;
    let mut plan = Vec::new();
    for bucket in order {
        if left == 0 {
            break;
        }
        let take = bucket.available().min(left);
        plan.push(Allocation {
            bucket_id: bucket.id.clone(),
            source: bucket.source.as_str().to_owned(),
            pages: take,
        });
        left -= take;
    }
    Ok(plan)
}

/// The bucket a committed page is charged to: the first bucket of the
/// reservation's split (spending order) that still holds an open page.
pub fn commit_bucket<'a>(split: &'a [String], open: &dyn Fn(&str) -> i64) -> Option<&'a String> {
    split.iter().find(|bucket| open(bucket) > 0)
}

/// The bucket a released page returns to: the last bucket of the split with an
/// open page, so pages that expire soonest stay held for commits.
pub fn release_bucket<'a>(split: &'a [String], open: &dyn Fn(&str) -> i64) -> Option<&'a String> {
    split.iter().rev().find(|bucket| open(bucket) > 0)
}

/// Pages moved from a top-up bucket with pages available to a paid bucket
/// in deficit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repayment {
    pub from: String,
    pub to: String,
    pub pages: i64,
}

/// Whether a bucket is a paid bucket in deficit (a reversal took back pages
/// it had already used).
pub fn in_deficit(bucket: &BucketView) -> bool {
    bucket.source.reversible() && bucket.available() < 0
}

/// How top-up pages repay top-up deficits (architecture §3.7, "the next
/// top-up repays the deficit first"): each bucket in deficit, oldest first, is
/// covered from the available pages of unexpired top-up buckets, oldest
/// first. Free and plan pages never repay a deficit (they are not refundable
/// purchases). What cannot be covered stays a deficit.
pub fn plan_repayment(buckets: &[BucketView], now: NaiveDateTime) -> Vec<Repayment> {
    let order =
        |a: &&BucketView, b: &&BucketView| (a.created_at, &a.id).cmp(&(b.created_at, &b.id));
    let mut deficits: Vec<&BucketView> = buckets.iter().filter(|b| in_deficit(b)).collect();
    deficits.sort_by(order);
    let mut sources: Vec<&BucketView> = buckets
        .iter()
        .filter(|b| {
            b.source.top_up()
                && !b.expired
                && b.expires_at.is_none_or(|at| at > now)
                && b.available() > 0
        })
        .collect();
    sources.sort_by(order);
    let mut left: Vec<i64> = sources.iter().map(|b| b.available()).collect();
    let mut plan = Vec::new();
    for deficit in deficits {
        let mut owed = -deficit.available();
        for (index, source) in sources.iter().enumerate() {
            if owed == 0 {
                break;
            }
            let take = left[index].min(owed);
            if take > 0 {
                plan.push(Repayment {
                    from: source.id.clone(),
                    to: deficit.id.clone(),
                    pages: take,
                });
                left[index] -= take;
                owed -= take;
            }
        }
    }
    plan
}

/// Why a ledger operation was refused.
#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    #[error("insufficient pages: needed {needed}, available {available}")]
    Insufficient { needed: i64, available: i64 },
    #[error("the page account is restricted")]
    Restricted,
    #[error("the reservation is closed")]
    ReservationClosed,
    #[error("page {0} is outside the reservation")]
    PageOutOfRange(i64),
    #[error("page already settled as {0:?}")]
    AlreadySettled(EntryType),
    #[error("not found")]
    NotFound,
    #[error("invalid ledger operation: {0}")]
    Invalid(&'static str),
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
}

/// Whether an idempotent operation wrote now or found its earlier write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied<T> {
    Applied(T),
    Replayed(T),
}

impl<T> Applied<T> {
    pub fn value(&self) -> &T {
        match self {
            Applied::Applied(value) | Applied::Replayed(value) => value,
        }
    }

    pub fn into_value(self) -> T {
        match self {
            Applied::Applied(value) | Applied::Replayed(value) => value,
        }
    }

    pub fn applied(&self) -> bool {
        matches!(self, Applied::Applied(_))
    }
}

/// Idempotency keys of the entries (unique in `OcrLedgerEntry`).
pub mod keys {
    pub fn settle(reservation: &str, page_no: i64) -> String {
        format!("settle:{reservation}:{page_no}")
    }
    pub fn reserve(reservation: &str, bucket: &str) -> String {
        format!("reserve:{reservation}:{bucket}")
    }
    pub fn release_rest(reservation: &str, bucket: &str) -> String {
        format!("release-rest:{reservation}:{bucket}")
    }
    pub fn refund(commit_entry: &str) -> String {
        format!("refund:{commit_entry}")
    }
    pub fn expire_bucket(bucket: &str) -> String {
        format!("expire:{bucket}")
    }
    /// A page that comes back to an already expired bucket expires with it.
    pub fn expire_after(entry: &str) -> String {
        format!("expire-after:{entry}")
    }
    pub fn free_grant(source: &str, user: &str) -> String {
        format!("grant:{source}:{user}")
    }
    /// A deficit repayment triggered by the entry with key `trigger`: the
    /// debit of `from` and the credit of `to`.
    pub fn repay(trigger: &str, from: &str, to: &str, side: &str) -> String {
        format!("repay:{trigger}:{from}:{to}:{side}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hour: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 10, 30)
            .unwrap()
            .and_hms_opt(hour, 0, 0)
            .unwrap()
    }

    fn bucket(
        id: &str,
        channel: BucketChannel,
        source: Source,
        total: i64,
        expires: Option<u32>,
    ) -> BucketView {
        BucketView {
            id: id.into(),
            channel,
            source,
            total,
            used: 0,
            reserved: 0,
            expires_at: expires.map(at),
            expired: false,
            created_at: at(0),
        }
    }

    #[test]
    fn browser_spends_plan_then_free_then_top_up_with_overflow() {
        let buckets = vec![
            bucket("topup", BucketChannel::Both, Source::Topup, 10_000, None),
            bucket(
                "free_b",
                BucketChannel::Browser,
                Source::FreeBrowser,
                2_000,
                None,
            ),
            bucket(
                "plan",
                BucketChannel::Browser,
                Source::Plan,
                1_500,
                Some(20),
            ),
            bucket("free_a", BucketChannel::Api, Source::FreeApi, 1_000, None),
        ];
        // The architecture §3.2 example: 4,000 pages = 1,500 plan + 2,000 free + 500 top-up.
        let plan = plan_reservation(&buckets, Channel::Browser, true, 4_000, at(1)).unwrap();
        let split: Vec<(&str, i64)> = plan
            .iter()
            .map(|a| (a.bucket_id.as_str(), a.pages))
            .collect();
        assert_eq!(split, [("plan", 1_500), ("free_b", 2_000), ("topup", 500)]);
        // Overflow off: browser jobs cannot touch top-up pages.
        assert_eq!(
            plan_reservation(&buckets, Channel::Browser, false, 4_000, at(1)),
            Err(Shortfall {
                needed: 4_000,
                available: 3_500
            })
        );
        // API jobs: free API first, then top-up; never browser pages.
        let plan = plan_reservation(&buckets, Channel::Api, true, 1_200, at(1)).unwrap();
        let split: Vec<(&str, i64)> = plan
            .iter()
            .map(|a| (a.bucket_id.as_str(), a.pages))
            .collect();
        assert_eq!(split, [("free_a", 1_000), ("topup", 200)]);
        assert_eq!(available_for(&buckets, Channel::Api, true, at(1)), 11_000);
    }

    #[test]
    fn expired_buckets_and_empty_requests_pay_nothing() {
        let buckets = vec![bucket(
            "plan",
            BucketChannel::Browser,
            Source::Plan,
            100,
            Some(2),
        )];
        assert_eq!(available_for(&buckets, Channel::Browser, true, at(3)), 0);
        assert!(plan_reservation(&buckets, Channel::Browser, true, 1, at(3)).is_err());
        assert!(plan_reservation(&buckets, Channel::Browser, true, 0, at(1)).is_err());
    }

    #[test]
    fn commits_draw_from_the_front_and_releases_return_to_the_back() {
        let split = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let open = |bucket: &str| match bucket {
            "a" => 0,
            "b" => 2,
            _ => 1,
        };
        assert_eq!(commit_bucket(&split, &open).map(String::as_str), Some("b"));
        assert_eq!(release_bucket(&split, &open).map(String::as_str), Some("c"));
        assert_eq!(commit_bucket(&split, &|_| 0), None);
    }

    #[test]
    fn entry_effects_match_the_table() {
        assert_eq!(EntryType::Commit.effect(1), (0, 1, -1));
        assert_eq!(EntryType::Expire.effect(-5), (-5, 0, 0));
        assert_eq!(EntryType::Refund.effect(1), (0, -1, 0));
        assert_eq!(EntryType::Reversal.effect(-7), (-7, 0, 0));
        for kind in EntryType::ALL {
            assert_eq!(EntryType::parse(kind.as_str()), Some(kind));
        }
        for source in Source::ALL {
            assert_eq!(Source::parse(source.as_str()), Some(source));
        }
    }

    #[test]
    fn deficits_are_repaid_from_top_up_pages_only_oldest_first() {
        let mut short = bucket("old", BucketChannel::Both, Source::Topup, 1_000, None);
        short.used = 1_500; // a reversal took back 500 pages already used
        let mut bonus = bucket("bonus", BucketChannel::Both, Source::TopupBonus, 300, None);
        bonus.created_at = at(1);
        let mut fresh = bucket("new", BucketChannel::Both, Source::Topup, 3_000, None);
        fresh.created_at = at(2);
        let free = bucket("free", BucketChannel::Api, Source::FreeApi, 1_000, None);
        assert!(in_deficit(&short) && !in_deficit(&fresh));
        let plan = plan_repayment(
            &[fresh.clone(), free.clone(), short.clone(), bonus.clone()],
            at(3),
        );
        assert_eq!(
            plan,
            [
                Repayment {
                    from: "bonus".into(),
                    to: "old".into(),
                    pages: 300
                },
                Repayment {
                    from: "new".into(),
                    to: "old".into(),
                    pages: 200
                },
            ]
        );
        // Nothing to repay from: the deficit stays.
        assert!(plan_repayment(&[short, free], at(3)).is_empty());
    }

    #[test]
    fn a_reversed_plan_period_may_run_a_deficit_that_top_up_pages_repay() {
        assert!(Source::Plan.reversible() && Source::Topup.reversible());
        assert!(!Source::FreeBrowser.reversible() && !Source::Adjustment.reversible());
        assert!(!Source::Plan.top_up(), "plan pages never repay a deficit");
        let mut period = bucket("plan", BucketChannel::Browser, Source::Plan, 0, Some(9));
        period.used = 1_200; // a chargeback took back every page, 1,200 already used
        let top_up = bucket("topup", BucketChannel::Both, Source::Topup, 3_000, None);
        let mut other_plan = bucket(
            "plan-2",
            BucketChannel::Browser,
            Source::Plan,
            5_000,
            Some(9),
        );
        other_plan.created_at = at(1);
        assert!(in_deficit(&period));
        assert_eq!(
            plan_repayment(&[period, top_up, other_plan], at(3)),
            [Repayment {
                from: "topup".into(),
                to: "plan".into(),
                pages: 1_200
            }]
        );
    }
}
