//! Which runnable tasks a lease takes (architecture §13.5, §15.2, §16): the
//! pure policy [`crate::queue::lease`] applies to a snapshot it reads under
//! one lock, so it is property-tested without a database.
//!
//! | Rule | Effect |
//! |---|---|
//! | Pages per minute (§13.5) | a person starts at most 300 page tasks a minute, free or paid (QF-9220; free was 10); the rest wait |
//! | Per person (QF-9221) | a person holds at most [`QueueLimits::max_leases_per_person`] leases at once (12): one job's pages run side by side up to it |
//! | Fair share (§15.2) | while other people's tasks wait, nobody holds more than 25 % of the pool (the live leases plus this lease), at least one task each |
//! | Free lane (§15.2) | a task of a person who never paid queues as if it arrived [`QueueLimits::free_lane_promotion`] later (QF-9220: zero, so free and paid work queue by arrival alone); API and re-render tasks as if [`PRIORITY_STEP_SECONDS`] earlier per priority step |
//! | Free-tier cap (§16) | once the free lane's AI cost of the UTC day reaches the owner's cap, free intake and page tasks wait for the next UTC day; paid tasks never do |
//! | Spend review (§16) | an account paused by the spend alert leases nothing until an admin clears it |
//!
//! Every rule only makes a task wait; none fails it. Work is conserved: a
//! slot stays empty only when every candidate is held by a rule of its own
//! person's (pages per minute, the per-person bound, the cap, a review),
//! never by the fair share.

use std::cmp::Ordering;
use std::collections::HashMap;

use chrono::NaiveDateTime;

use crate::config::QueueLimits;

/// How much earlier a task queues per priority step (API jobs 1, a re-render
/// after an edit 2, browser jobs 0).
pub const PRIORITY_STEP_SECONDS: i64 = 60;

/// One runnable task (queued and due, or leased with an expired lease).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    pub user_id: String,
    /// `intake` | `page` | `finalize`
    pub stage: String,
    pub priority: i32,
    pub page_no: i32,
    pub available_at: NaiveDateTime,
    /// Leased before (a retry, a batch poll, a crashed worker's task): it
    /// already counted against pages per minute and does not count again.
    pub started: bool,
}

impl Candidate {
    /// A page task never started counts against pages per minute.
    pub fn starts_a_page(&self) -> bool {
        self.stage == "page" && !self.started
    }
}

/// What the lease knows about a person when it chooses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UserState {
    /// Any confirmed purchase (a top-up or a plan): the paid lane.
    pub paid: bool,
    /// Paused by the spend alert.
    pub under_review: bool,
    /// Leases this person holds now (not expired).
    pub live_leases: i64,
    /// Page tasks this person started in the last minute.
    pub pages_last_minute: i64,
}

/// The queue at the moment of the lease.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub now: NaiveDateTime,
    /// Every live lease, all people together.
    pub live_leases: i64,
    /// The free lane's AI cost of the UTC day reached the owner's cap.
    pub free_cap_reached: bool,
    pub users: HashMap<String, UserState>,
}

impl Snapshot {
    pub fn user(&self, user_id: &str) -> UserState {
        self.users.get(user_id).copied().unwrap_or_default()
    }
}

/// Why a candidate cannot be leased now whatever else is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// Its account is paused for a spend review.
    Review,
    /// The free tier's daily cost cap is reached (intake and page tasks).
    FreeCap,
}

/// The candidate's own hold, if any (pages per minute depends on what else
/// is chosen, so it is not one).
pub fn held(candidate: &Candidate, snapshot: &Snapshot) -> Option<Held> {
    let user = snapshot.user(&candidate.user_id);
    if user.under_review {
        Some(Held::Review)
    } else if !user.paid && snapshot.free_cap_reached && candidate.stage != "finalize" {
        Some(Held::FreeCap)
    } else {
        None
    }
}

/// Pages a person may start per minute.
pub fn pages_per_minute(user: UserState, limits: &QueueLimits) -> i64 {
    if user.paid {
        limits.pages_per_minute_paid
    } else {
        limits.pages_per_minute_free
    }
}

/// The most leases one person may hold while others wait: 25 % of the pool
/// (live leases plus the slots this lease fills), at least one.
pub fn fair_share(snapshot: &Snapshot, slots: usize, limits: &QueueLimits) -> i64 {
    let pool = snapshot.live_leases.max(0) + slots as i64;
    (pool * limits.fair_share_percent.clamp(1, 100) / 100).max(1)
}

/// The time a candidate queues at: its due time, later in the free lane,
/// earlier per priority step.
pub fn queue_time(
    candidate: &Candidate,
    snapshot: &Snapshot,
    limits: &QueueLimits,
) -> NaiveDateTime {
    let mut at = candidate.available_at
        - chrono::Duration::seconds(PRIORITY_STEP_SECONDS * i64::from(candidate.priority));
    if !snapshot.user(&candidate.user_id).paid {
        at += chrono::Duration::from_std(limits.free_lane_promotion)
            .unwrap_or(chrono::Duration::minutes(5));
    }
    at
}

fn order(a: &Candidate, b: &Candidate, snapshot: &Snapshot, limits: &QueueLimits) -> Ordering {
    queue_time(a, snapshot, limits)
        .cmp(&queue_time(b, snapshot, limits))
        .then(a.page_no.cmp(&b.page_no))
        .then(a.id.cmp(&b.id))
}

/// Chooses up to `slots` candidates; returns their indices in lease order.
pub fn select(
    candidates: &[Candidate],
    snapshot: &Snapshot,
    limits: &QueueLimits,
    slots: usize,
) -> Vec<usize> {
    let mut order_: Vec<usize> = (0..candidates.len())
        .filter(|&i| held(&candidates[i], snapshot).is_none())
        .collect();
    order_.sort_by(|&a, &b| order(&candidates[a], &candidates[b], snapshot, limits));
    let mut holding: HashMap<&str, i64> = HashMap::new();
    let mut started: HashMap<&str, i64> = HashMap::new();
    for candidate in candidates {
        let user = snapshot.user(&candidate.user_id);
        holding
            .entry(&candidate.user_id)
            .or_insert(user.live_leases.max(0));
        started
            .entry(&candidate.user_id)
            .or_insert(user.pages_last_minute.max(0));
    }
    let mut picked = Vec::new();
    let mut taken = vec![false; candidates.len()];
    let mut cap = fair_share(snapshot, slots, limits);
    let person_cap = limits.max_leases_per_person.max(1);
    // Each pass gives every person at most `cap`; a pass that left someone
    // out only for the share raises it by one, so leftover slots go round
    // the people still waiting instead of to whoever queued first.
    loop {
        let mut capped = false;
        for &i in &order_ {
            if picked.len() >= slots {
                break;
            }
            if taken[i] {
                continue;
            }
            let candidate = &candidates[i];
            let user = candidate.user_id.as_str();
            if candidate.starts_a_page()
                && started[user] >= pages_per_minute(snapshot.user(user), limits)
            {
                continue;
            }
            // QF-9221: the per-person bound is the person's own hold, not
            // the share: it never raises the share for others.
            if holding[user] >= person_cap {
                continue;
            }
            if holding[user] >= cap {
                capped = true;
                continue;
            }
            taken[i] = true;
            picked.push(i);
            *holding.get_mut(user).unwrap() += 1;
            if candidate.starts_a_page() {
                *started.get_mut(user).unwrap() += 1;
            }
        }
        if picked.len() >= slots || !capped {
            return picked;
        }
        cap += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashSet};

    fn at(seconds: i64) -> NaiveDateTime {
        chrono::DateTime::from_timestamp(1_800_000_000 + seconds, 0)
            .unwrap()
            .naive_utc()
    }

    fn task(id: &str, user: &str, stage: &str, available: i64) -> Candidate {
        Candidate {
            id: id.to_owned(),
            user_id: user.to_owned(),
            stage: stage.to_owned(),
            priority: 0,
            page_no: 1,
            available_at: at(available),
            started: false,
        }
    }

    fn snapshot(now: i64, users: &[(&str, UserState)]) -> Snapshot {
        Snapshot {
            now: at(now),
            live_leases: users.iter().map(|(_, u)| u.live_leases).sum(),
            free_cap_reached: false,
            users: users
                .iter()
                .map(|(id, state)| ((*id).to_owned(), *state))
                .collect(),
        }
    }

    const PAID: UserState = UserState {
        paid: true,
        under_review: false,
        live_leases: 0,
        pages_last_minute: 0,
    };
    const FREE: UserState = UserState {
        paid: false,
        under_review: false,
        live_leases: 0,
        pages_last_minute: 0,
    };

    /// The lanes as they were before QF-9220 (free: 10 pages a minute and
    /// five minutes behind paid work), with no per-person bound: the
    /// mechanism stays and is still tested; the defaults no longer use it.
    fn lanes() -> QueueLimits {
        QueueLimits {
            pages_per_minute_free: 10,
            pages_per_minute_paid: 300,
            free_lane_promotion: std::time::Duration::from_secs(5 * 60),
            max_leases_per_person: i64::MAX,
            ..QueueLimits::default()
        }
    }

    fn ids(candidates: &[Candidate], picked: &[usize]) -> Vec<String> {
        picked.iter().map(|&i| candidates[i].id.clone()).collect()
    }

    #[test]
    fn pages_per_minute_hold_the_rest_and_never_drop_them() {
        let limits = lanes();
        let free: Vec<Candidate> = (0..15)
            .map(|n| task(&format!("f{n:02}"), "free", "page", n))
            .collect();
        let snap = snapshot(100, &[("free", FREE)]);
        let picked = select(&free, &snap, &limits, 64);
        assert_eq!(picked.len(), 10, "10 pages a minute without a purchase");
        let mut state = FREE;
        state.pages_last_minute = 7;
        let snap = snapshot(100, &[("free", state)]);
        assert_eq!(select(&free, &snap, &limits, 64).len(), 3);
        // A retry or a batch poll was counted when it first started.
        let mut again = free.clone();
        for task in &mut again {
            task.started = true;
        }
        state.pages_last_minute = 10;
        let snap = snapshot(100, &[("free", state)]);
        assert_eq!(select(&again, &snap, &limits, 64).len(), 15);
        // Intake and finalize are not pages.
        let other = vec![
            task("i", "free", "intake", 0),
            task("z", "free", "finalize", 0),
        ];
        assert_eq!(select(&other, &snap, &limits, 64).len(), 2);
        let paid: Vec<Candidate> = (0..400)
            .map(|n| task(&format!("p{n:03}"), "paid", "page", n))
            .collect();
        let snap = snapshot(500, &[("paid", PAID)]);
        assert_eq!(select(&paid, &snap, &limits, 1000).len(), 300);
    }

    #[test]
    fn nobody_holds_more_than_a_quarter_while_others_wait() {
        let limits = QueueLimits::default();
        let mut candidates: Vec<Candidate> = (0..20)
            .map(|n| task(&format!("a{n:02}"), "a", "page", n))
            .collect();
        candidates.push(task("b0", "b", "page", 50));
        candidates.push(task("c0", "c", "page", 60));
        let mut a = PAID;
        a.live_leases = 3;
        let snap = snapshot(100, &[("a", a), ("b", PAID), ("c", PAID)]);
        // Pool 3 live + 5 slots = 8: a quarter is 2, and `a` already holds 3.
        let picked = ids(&candidates, &select(&candidates, &snap, &limits, 5));
        assert_eq!(picked[..2], ["b0".to_owned(), "c0".to_owned()]);
        assert_eq!(picked.len(), 5, "work-conserving: the rest go to `a`");
        // Alone in the queue, a person may fill the pool.
        let alone: Vec<Candidate> = candidates[..20].to_vec();
        assert_eq!(select(&alone, &snap, &limits, 8).len(), 8);
    }

    #[test]
    fn the_free_lane_queues_behind_fresh_paid_work_but_not_forever() {
        let limits = lanes();
        let candidates = vec![
            task("free-early", "f", "page", 0),
            task("paid-later", "p", "page", 120),
            task("paid-much-later", "q", "page", 400),
        ];
        let snap = snapshot(500, &[("f", FREE), ("p", PAID), ("q", PAID)]);
        assert_eq!(
            ids(&candidates, &select(&candidates, &snap, &limits, 1)),
            ["paid-later"],
            "a free task queues five minutes behind"
        );
        assert_eq!(
            ids(&candidates, &select(&candidates, &snap, &limits, 2)),
            ["paid-later", "free-early"],
            "and ahead of paid work that arrived over five minutes after it"
        );
        let mut api = task("api", "q", "page", 30);
        api.priority = 1;
        let browser = task("browser", "p", "page", 0);
        let both = vec![browser, api];
        let snap = snapshot(500, &[("p", PAID), ("q", PAID)]);
        assert_eq!(
            ids(&both, &select(&both, &snap, &limits, 1)),
            ["api"],
            "API work queues a minute earlier"
        );
    }

    #[test]
    fn the_free_cap_and_a_spend_review_hold_tasks_and_paid_work_runs_on() {
        let limits = QueueLimits::default();
        let candidates = vec![
            task("free-intake", "f", "intake", 0),
            task("free-page", "f", "page", 0),
            task("free-finalize", "f", "finalize", 0),
            task("paid-page", "p", "page", 0),
            task("reviewed", "r", "finalize", 0),
        ];
        let mut reviewed = PAID;
        reviewed.under_review = true;
        let mut snap = snapshot(100, &[("f", FREE), ("p", PAID), ("r", reviewed)]);
        snap.free_cap_reached = true;
        let mut picked = ids(&candidates, &select(&candidates, &snap, &limits, 10));
        picked.sort();
        assert_eq!(picked, ["free-finalize", "paid-page"]);
        snap.free_cap_reached = false;
        assert_eq!(select(&candidates, &snap, &limits, 10).len(), 4);
    }

    /// A small deterministic generator (no extra dependency).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    fn random_case(rng: &mut Lcg) -> (Vec<Candidate>, Snapshot, usize) {
        let users = 1 + rng.below(6) as usize;
        let mut states = Vec::new();
        for u in 0..users {
            states.push((
                format!("u{u}"),
                UserState {
                    paid: rng.below(2) == 0,
                    under_review: rng.below(10) == 0,
                    live_leases: rng.below(6) as i64,
                    pages_last_minute: [0, 3, 9, 10, 299, 300][rng.below(6) as usize],
                },
            ));
        }
        let stages = ["intake", "page", "page", "page", "finalize"];
        let count = rng.below(40) as usize;
        let candidates = (0..count)
            .map(|n| Candidate {
                id: format!("t{n:03}"),
                user_id: states[rng.below(users as u64) as usize].0.clone(),
                stage: stages[rng.below(5) as usize].to_owned(),
                priority: rng.below(3) as i32,
                page_no: rng.below(5) as i32,
                available_at: at(rng.below(900) as i64),
                started: rng.below(4) == 0,
            })
            .collect();
        let snapshot = Snapshot {
            now: at(1_000),
            live_leases: states.iter().map(|(_, s)| s.live_leases).sum::<i64>()
                + rng.below(4) as i64,
            free_cap_reached: rng.below(3) == 0,
            users: states.into_iter().collect(),
        };
        (candidates, snapshot, 1 + rng.below(12) as usize)
    }

    #[test]
    fn property_every_lease_respects_the_caps_and_conserves_work() {
        let limits = QueueLimits::default();
        let mut rng = Lcg(0x5eed_0ce1);
        for case in 0..5_000 {
            let (candidates, snap, slots) = random_case(&mut rng);
            let picked = select(&candidates, &snap, &limits, slots);
            let unique: HashSet<usize> = picked.iter().copied().collect();
            assert_eq!(unique.len(), picked.len(), "case {case}: picked twice");
            assert!(picked.len() <= slots, "case {case}: over the slots");
            let mut started: BTreeMap<&str, i64> = BTreeMap::new();
            let mut holding: BTreeMap<&str, i64> = BTreeMap::new();
            for &i in &picked {
                let c = &candidates[i];
                assert_eq!(held(c, &snap), None, "case {case}: {c:?} was held");
                *holding.entry(&c.user_id).or_default() += 1;
                if c.starts_a_page() {
                    *started.entry(&c.user_id).or_default() += 1;
                }
            }
            for (user, n) in &holding {
                assert!(
                    *n == 0 || snap.user(user).live_leases + n <= limits.max_leases_per_person,
                    "case {case}: {user} holds over the per-person bound"
                );
            }
            for (user, n) in &started {
                let state = snap.user(user);
                assert!(
                    state.pages_last_minute + n <= pages_per_minute(state, &limits) || *n == 0,
                    "case {case}: {user} started {n} pages over its minute"
                );
            }
            // Blocked = held, the person's own bound (QF-9221), or a page
            // start over the person's minute.
            let blocked = |i: usize| {
                let c = &candidates[i];
                held(c, &snap).is_some()
                    || snap.user(&c.user_id).live_leases
                        + holding.get(c.user_id.as_str()).copied().unwrap_or(0)
                        >= limits.max_leases_per_person
                    || (c.starts_a_page()
                        && snap.user(&c.user_id).pages_last_minute
                            + started.get(c.user_id.as_str()).copied().unwrap_or(0)
                            >= pages_per_minute(snap.user(&c.user_id), &limits))
            };
            let waiting: Vec<usize> = (0..candidates.len())
                .filter(|i| !unique.contains(i) && !blocked(*i))
                .collect();
            if picked.len() < slots {
                assert!(
                    waiting.is_empty(),
                    "case {case}: a slot stayed empty while {waiting:?} could run"
                );
            }
            // Over the share only while nobody else could take the slot,
            // or the others got as much (one at a time, round the queue).
            let share = fair_share(&snap, slots, &limits);
            for (user, n) in &holding {
                let total = snap.user(user).live_leases + n;
                if total > share {
                    for &w in &waiting {
                        let other = &candidates[w].user_id;
                        if other != user {
                            let theirs = snap.user(other).live_leases
                                + holding.get(other.as_str()).copied().unwrap_or(0);
                            assert!(
                                theirs + 1 >= total,
                                "case {case}: {user} holds {total} (share {share}) while {other} holds {theirs} and waits"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Ticks of 10 s on a pool that every lease fills, with paid work
    /// arriving as fast as the pool drains it: every task, free ones
    /// included, is leased, a free task within the lane's handicap plus a
    /// few ticks, and no person ever starts more pages in a minute than the
    /// limit allows.
    #[test]
    fn property_no_task_starves_under_saturation() {
        let limits = QueueLimits::default();
        let tick = 10i64;
        for seed in 0..40u64 {
            let mut rng = Lcg(seed + 11);
            let flooders = 2 + rng.below(6) as usize;
            let slots = 2 + rng.below(6) as usize;
            let mut queue: Vec<(Candidate, i64)> = Vec::new();
            let mut users: HashMap<String, UserState> = HashMap::new();
            for f in 0..flooders {
                users.insert(format!("paid{f}"), PAID);
            }
            for free in 0..3 {
                users.insert(format!("free{free}"), FREE);
                for page in 0..3 {
                    queue.push((
                        Candidate {
                            id: format!("free{free}-{page}"),
                            user_id: format!("free{free}"),
                            stage: "page".to_owned(),
                            priority: 0,
                            page_no: page + 1,
                            available_at: at(0),
                            started: false,
                        },
                        0,
                    ));
                }
            }
            let mut starts: Vec<(String, i64)> = Vec::new();
            let mut leased_at: HashMap<String, i64> = HashMap::new();
            let mut next = 0;
            let horizon = 200;
            for step in 0..horizon {
                let now = step * tick;
                // Paid work arrives at about the pool's rate for 100 ticks.
                if step < 100 {
                    for _ in 0..slots {
                        let f = rng.below(flooders as u64);
                        queue.push((
                            Candidate {
                                id: format!("p{next:05}"),
                                user_id: format!("paid{f}"),
                                stage: "page".to_owned(),
                                priority: rng.below(2) as i32,
                                page_no: 1,
                                available_at: at(now),
                                started: false,
                            },
                            now,
                        ));
                        next += 1;
                    }
                }
                let mut snap = Snapshot {
                    now: at(now),
                    live_leases: 0,
                    free_cap_reached: false,
                    users: users.clone(),
                };
                for (user, state) in snap.users.iter_mut() {
                    state.pages_last_minute = starts
                        .iter()
                        .filter(|(u, t)| u == user && *t > now - 60)
                        .count() as i64;
                }
                let candidates: Vec<Candidate> = queue.iter().map(|(c, _)| c.clone()).collect();
                let picked = select(&candidates, &snap, &limits, slots);
                let picked: HashSet<usize> = picked.into_iter().collect();
                for &i in &picked {
                    starts.push((candidates[i].user_id.clone(), now));
                    leased_at.insert(candidates[i].id.clone(), now);
                }
                // Leased tasks finish within the tick.
                queue = queue
                    .into_iter()
                    .enumerate()
                    .filter(|(i, _)| !picked.contains(i))
                    .map(|(_, t)| t)
                    .collect();
                for (user, state) in &users {
                    let window = starts
                        .iter()
                        .filter(|(u, t)| u == user && *t > now - 60)
                        .count() as i64;
                    assert!(
                        window <= pages_per_minute(*state, &limits),
                        "seed {seed}: {user} started {window} pages in a minute"
                    );
                }
            }
            assert!(
                queue.is_empty(),
                "seed {seed}: {} tasks never ran",
                queue.len()
            );
            let handicap = limits.free_lane_promotion.as_secs() as i64;
            for free in 0..3 {
                for page in 0..3 {
                    let id = format!("free{free}-{page}");
                    let waited = leased_at[&id];
                    // Strict lanes would hold it until the paid work stops (1,000 s).
                    assert!(
                        waited <= handicap + 30 * tick,
                        "seed {seed}: {id} waited {waited} s"
                    );
                }
            }
        }
    }
    /// QF-9220: by default a person who never paid queues, starts pages and
    /// holds leases exactly as a paying person does.
    #[test]
    fn free_and_paid_work_queue_alike_by_default() {
        let limits = QueueLimits::default();
        let candidates = vec![
            task("free-early", "f", "page", 0),
            task("paid-later", "p", "page", 120),
        ];
        let snap = snapshot(500, &[("f", FREE), ("p", PAID)]);
        assert_eq!(
            ids(&candidates, &select(&candidates, &snap, &limits, 1)),
            ["free-early"],
            "first come, first served"
        );
        assert_eq!(pages_per_minute(FREE, &limits), pages_per_minute(PAID, &limits));
        let free: Vec<Candidate> = (0..40)
            .map(|n| task(&format!("f{n:02}"), "f", "page", n))
            .collect();
        let paid: Vec<Candidate> = (0..40)
            .map(|n| task(&format!("p{n:02}"), "p", "page", n))
            .collect();
        let alone_free = snapshot(500, &[("f", FREE)]);
        let alone_paid = snapshot(500, &[("p", PAID)]);
        assert_eq!(
            select(&free, &alone_free, &limits, 64).len(),
            select(&paid, &alone_paid, &limits, 64).len()
        );
    }

    /// QF-9221: one person (so one job) holds at most twelve leases; the
    /// other slots stay for other people.
    #[test]
    fn one_person_holds_at_most_the_per_person_bound() {
        let limits = QueueLimits::default();
        let mut candidates: Vec<Candidate> = (0..52)
            .map(|n| task(&format!("a{n:02}"), "a", "page", n))
            .collect();
        let alone = snapshot(100, &[("a", FREE)]);
        assert_eq!(select(&candidates, &alone, &limits, 16).len(), 12);
        let mut a = FREE;
        a.live_leases = 12;
        let busy = snapshot(100, &[("a", a)]);
        assert!(select(&candidates, &busy, &limits, 4).is_empty(), "a slot waits rather than overshoot");
        candidates.push(task("b0", "b", "page", 90));
        let busy = snapshot(100, &[("a", a), ("b", PAID)]);
        assert_eq!(ids(&candidates, &select(&candidates, &busy, &limits, 4)), ["b0"]);
    }

    /// Seconds until one person's job of `pages` pages is read on an idle
    /// queue: each page takes `page_seconds`, and the worker leases into its
    /// free slots every second (QF-9221 timing model; production per-page
    /// times are measured, this is the scheduling on top of them).
    fn job_seconds(limits: &QueueLimits, user: UserState, slots: usize, pages: usize, page_seconds: i64) -> i64 {
        let mut queued: Vec<Candidate> = (0..pages)
            .map(|n| Candidate {
                id: format!("p{n:03}"),
                user_id: "u".to_owned(),
                stage: "page".to_owned(),
                priority: 0,
                page_no: n as i32 + 1,
                available_at: at(0),
                started: false,
            })
            .collect();
        let mut running: Vec<i64> = Vec::new();
        let mut starts: Vec<i64> = Vec::new();
        let mut done = 0;
        let mut now = 0;
        loop {
            let before = running.len();
            running.retain(|&end| end > now);
            done += before - running.len();
            if done >= pages {
                return now;
            }
            let mut state = user;
            state.live_leases = running.len() as i64;
            state.pages_last_minute = starts.iter().filter(|&&t| t > now - 60).count() as i64;
            let snap = Snapshot {
                now: at(now),
                live_leases: running.len() as i64,
                free_cap_reached: false,
                users: [("u".to_owned(), state)].into_iter().collect(),
            };
            let picked: HashSet<usize> = select(&queued, &snap, limits, slots.saturating_sub(running.len()))
                .into_iter()
                .collect();
            for _ in &picked {
                running.push(now + page_seconds);
                starts.push(now);
            }
            queued = queued
                .into_iter()
                .enumerate()
                .filter(|(i, _)| !picked.contains(i))
                .map(|(_, c)| c)
                .collect();
            now += 1;
            assert!(now < 100_000, "the job never finished");
        }
    }

    /// QF-9220/QF-9221: a 52-page and a 10-page job, 10 s a page (Haiku's
    /// measured page time on production), before and after. Before: a free
    /// person's 10 pages a minute on the worker's old 4 slots; after: anybody
    /// on the default 16 slots with the per-person bound.
    #[test]
    fn a_long_job_reads_in_about_the_time_of_a_few_pages() {
        let after = QueueLimits::default();
        let before = lanes();
        let free_before = job_seconds(&before, FREE, 4, 52, 10);
        let paid_before = job_seconds(&before, PAID, 4, 52, 10);
        let free_after = job_seconds(&after, FREE, 16, 52, 10);
        let paid_after = job_seconds(&after, PAID, 16, 52, 10);
        let ten_before = job_seconds(&before, FREE, 4, 10, 10);
        let ten_after = job_seconds(&after, FREE, 16, 10, 10);
        eprintln!(
            "52 pages: free {free_before} s -> {free_after} s, paid {paid_before} s -> {paid_after} s; 10 pages: free {ten_before} s -> {ten_after} s"
        );
        assert_eq!(free_after, paid_after, "free and paid alike");
        assert!(free_after <= 50, "five rounds of twelve pages: {free_after} s");
        assert!(ten_after <= 10, "ten pages side by side: {ten_after} s");
        assert!(free_before >= 300 && paid_before >= 130, "the old lanes: {free_before} s, {paid_before} s");
    }
}
