//! Job cost guard (architecture §11.4, plan §5.4): the job's AI budget is
//! checked before every call, and re-reads and repairs draw on a separate
//! allowance capped at a share (30%) of what the first pass spent.

use std::sync::Mutex;

use crate::error::{ModelError, ModelErrorKind};
use crate::types::SpendClass;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CostSnapshot {
    pub budget_micro_usd: u64,
    pub first_pass_micro_usd: u64,
    pub repair_micro_usd: u64,
}

impl CostSnapshot {
    pub fn total(&self) -> u64 {
        self.first_pass_micro_usd + self.repair_micro_usd
    }
}

#[derive(Debug)]
pub struct CostGuard {
    repair_percent: u64,
    state: Mutex<CostSnapshot>,
}

impl CostGuard {
    pub const DEFAULT_REPAIR_PERCENT: u64 = 30;

    pub fn new(budget_micro_usd: u64) -> Self {
        Self::with_repair_percent(budget_micro_usd, Self::DEFAULT_REPAIR_PERCENT)
    }

    pub fn with_repair_percent(budget_micro_usd: u64, repair_percent: u64) -> Self {
        CostGuard {
            repair_percent: repair_percent.min(100),
            state: Mutex::new(CostSnapshot {
                budget_micro_usd,
                ..CostSnapshot::default()
            }),
        }
    }

    /// The repair / re-read allowance: `repair_percent` of first-pass spend.
    pub fn repair_cap(&self) -> u64 {
        let s = self.state.lock().unwrap();
        s.first_pass_micro_usd.saturating_mul(self.repair_percent) / 100
    }

    /// Refuses a call whose worst-case `estimate` would break the budget.
    pub fn check(&self, class: SpendClass, estimate: u64) -> Result<(), ModelError> {
        let s = *self.state.lock().unwrap();
        if s.total().saturating_add(estimate) > s.budget_micro_usd {
            return Err(ModelError::new(
                ModelErrorKind::BudgetExceeded,
                "The job's AI budget is spent.",
            ));
        }
        if class == SpendClass::Repair {
            let cap = s.first_pass_micro_usd.saturating_mul(self.repair_percent) / 100;
            if s.repair_micro_usd.saturating_add(estimate) > cap {
                return Err(ModelError::new(
                    ModelErrorKind::BudgetExceeded,
                    "Re-reads and repairs reached their share of the first-pass cost.",
                ));
            }
        }
        Ok(())
    }

    /// Records what a call actually cost (including failed attempts).
    pub fn record(&self, class: SpendClass, actual: u64) {
        let mut s = self.state.lock().unwrap();
        match class {
            SpendClass::FirstPass => {
                s.first_pass_micro_usd = s.first_pass_micro_usd.saturating_add(actual)
            }
            SpendClass::Repair => s.repair_micro_usd = s.repair_micro_usd.saturating_add(actual),
        }
    }

    pub fn snapshot(&self) -> CostSnapshot {
        *self.state.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_and_repair_share_are_enforced() {
        let g = CostGuard::new(1_000);
        assert!(
            g.check(SpendClass::Repair, 1).is_err(),
            "no repair before any first pass"
        );
        g.check(SpendClass::FirstPass, 600).unwrap();
        g.record(SpendClass::FirstPass, 600);
        assert_eq!(g.repair_cap(), 180);
        g.check(SpendClass::Repair, 180).unwrap();
        assert_eq!(
            g.check(SpendClass::Repair, 181).unwrap_err().kind,
            ModelErrorKind::BudgetExceeded
        );
        g.record(SpendClass::Repair, 100);
        assert!(g.check(SpendClass::Repair, 81).is_err());
        g.check(SpendClass::FirstPass, 300).unwrap();
        assert!(g.check(SpendClass::FirstPass, 301).is_err());
        assert_eq!(g.snapshot().total(), 700);
    }

    /// Property: whatever the sequence, a guard that is consulted before
    /// every call never lets total spend exceed the budget, and repair spend
    /// never exceeds 30% of first-pass spend (when actual <= estimate).
    #[test]
    fn invariants_hold_over_random_sequences() {
        let mut seed = 99u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..200 {
            let g = CostGuard::new(10_000 + rnd() % 100_000);
            for _ in 0..300 {
                let class = if rnd() % 3 == 0 {
                    SpendClass::Repair
                } else {
                    SpendClass::FirstPass
                };
                let estimate = rnd() % 2_000;
                if g.check(class, estimate).is_ok() {
                    g.record(class, rnd() % (estimate + 1));
                }
                let s = g.snapshot();
                assert!(s.total() <= s.budget_micro_usd);
                assert!(s.repair_micro_usd * 100 <= s.first_pass_micro_usd * 30);
            }
        }
    }
}
