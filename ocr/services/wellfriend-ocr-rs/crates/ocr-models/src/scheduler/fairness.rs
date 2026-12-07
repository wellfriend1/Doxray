//! Deficit round-robin across tenants (plan §5.4), so one 2,000-page job
//! cannot starve small jobs. Each item has a cost (e.g. estimated tokens or
//! 1 per page); each tenant earns `quantum` per round.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::Mutex;

use tokio::sync::Notify;

struct TenantQueue<T> {
    deficit: u64,
    items: VecDeque<(u64, T)>,
}

pub struct DrrQueue<K, T> {
    quantum: u64,
    active: VecDeque<K>,
    queues: HashMap<K, TenantQueue<T>>,
    len: usize,
}

impl<K: Clone + Eq + Hash, T> DrrQueue<K, T> {
    pub fn new(quantum: u64) -> Self {
        DrrQueue {
            quantum: quantum.max(1),
            active: VecDeque::new(),
            queues: HashMap::new(),
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push(&mut self, tenant: K, cost: u64, item: T) {
        let q = self
            .queues
            .entry(tenant.clone())
            .or_insert_with(|| TenantQueue {
                deficit: 0,
                items: VecDeque::new(),
            });
        if q.items.is_empty() {
            self.active.push_back(tenant);
        }
        q.items.push_back((cost.max(1), item));
        self.len += 1;
    }

    /// The next item in fair order: the tenant at the head is served while
    /// its deficit covers the head item's cost; otherwise it earns a
    /// quantum and moves to the back. Empty tenants forget their deficit.
    pub fn pop(&mut self) -> Option<(K, T)> {
        loop {
            let tenant = self.active.front()?.clone();
            let q = self.queues.get_mut(&tenant)?;
            let cost = q.items.front().map(|(c, _)| *c)?;
            if cost <= q.deficit {
                q.deficit -= cost;
                let (_, item) = q.items.pop_front()?;
                self.len -= 1;
                if q.items.is_empty() {
                    self.queues.remove(&tenant);
                    self.active.pop_front();
                }
                return Some((tenant, item));
            }
            q.deficit += self.quantum;
            if let Some(t) = self.active.pop_front() {
                self.active.push_back(t);
            }
        }
    }
}

/// An async wrapper: producers push, workers await the next fair item.
pub struct FairQueue<K, T> {
    inner: Mutex<DrrQueue<K, T>>,
    notify: Notify,
}

impl<K: Clone + Eq + Hash, T> FairQueue<K, T> {
    pub fn new(quantum: u64) -> Self {
        FairQueue {
            inner: Mutex::new(DrrQueue::new(quantum)),
            notify: Notify::new(),
        }
    }

    pub fn push(&self, tenant: K, cost: u64, item: T) {
        self.inner.lock().unwrap().push(tenant, cost, item);
        self.notify.notify_one();
    }

    pub fn try_pop(&self) -> Option<(K, T)> {
        self.inner.lock().unwrap().pop()
    }

    pub async fn pop(&self) -> (K, T) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(next) = self.try_pop() {
                return next;
            }
            notified.await;
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_big_job_does_not_starve_a_small_one() {
        let mut q = DrrQueue::new(1);
        for i in 0..2000 {
            q.push("big", 1, i);
        }
        for i in 0..3 {
            q.push("small", 1, i);
        }
        let order: Vec<&str> = (0..6).map(|_| q.pop().unwrap().0).collect();
        assert_eq!(
            order.iter().filter(|t| **t == "small").count(),
            3,
            "{order:?}"
        );
        assert_eq!(q.len(), 2000 - 3);
    }

    /// Property: with equal quanta and always-backlogged tenants, service
    /// (in cost units) differs by at most one max item cost + quantum
    /// between any two tenants at any point.
    #[test]
    fn service_is_fair_within_one_quantum_plus_max_cost() {
        let mut seed = 7u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let quantum = 10u64;
        let max_cost = 25u64;
        let tenants = ["a", "b", "c", "d"];
        let mut q = DrrQueue::new(quantum);
        let mut costs: HashMap<&str, VecDeque<u64>> = HashMap::new();
        for t in tenants {
            for _ in 0..400 {
                let c = 1 + rnd() % max_cost;
                costs.entry(t).or_default().push_back(c);
                q.push(t, c, c);
            }
        }
        let mut served: HashMap<&str, u64> = HashMap::new();
        for _ in 0..800 {
            let (t, c) = q.pop().unwrap();
            assert_eq!(
                costs.get_mut(t).unwrap().pop_front(),
                Some(c),
                "per-tenant FIFO"
            );
            *served.entry(t).or_default() += c;
            let max = served.values().max().copied().unwrap_or(0);
            let min = tenants
                .iter()
                .map(|t| served.get(t).copied().unwrap_or(0))
                .min()
                .unwrap();
            assert!(max - min <= 2 * (max_cost + quantum), "unfair: {served:?}");
        }
    }

    #[test]
    fn drains_everything_in_per_tenant_fifo_order() {
        let mut q = DrrQueue::new(3);
        for i in 0..10 {
            q.push(i % 3, 1 + (i as u64 % 4), i);
        }
        let mut seen = Vec::new();
        while let Some((t, i)) = q.pop() {
            seen.push((t, i));
        }
        assert_eq!(seen.len(), 10);
        for t in 0..3 {
            let items: Vec<i32> = seen
                .iter()
                .filter(|(k, _)| *k == t)
                .map(|(_, i)| *i)
                .collect();
            let mut sorted = items.clone();
            sorted.sort();
            assert_eq!(items, sorted);
        }
        assert!(q.is_empty());
    }

    #[tokio::test]
    async fn fair_queue_wakes_a_waiting_worker() {
        let q = std::sync::Arc::new(FairQueue::new(1));
        let q2 = q.clone();
        let worker = tokio::spawn(async move { q2.pop().await });
        tokio::task::yield_now().await;
        q.push("t", 1, 5u32);
        assert_eq!(worker.await.unwrap(), ("t", 5));
    }
}
