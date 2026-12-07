//! Billing subject resolution for metered calls (docs/platform/organisations-
//! design.md §4, slice 2c, QF-2230..QF-2233).
//!
//! Credits and request units stay on the per-user ledgers; an organisation
//! never gets a balance of its own. Every metered call inside an organisation
//! resolves a *billing subject*, the user whose balance is charged:
//!
//! * **Personal tenant** (no organisation, or the caller's own personal
//!   organisation): the acting user, with no extra lock or read. This is
//!   today's behaviour, unchanged.
//! * **Standard shared organisation:** the primary owner, then each active
//!   linked owner in `ownerLinkOrder`. The first owner whose remaining balance
//!   covers the whole charge is charged; a charge is never split. When nobody
//!   can pay, the refusal names the organisation pool.
//! * **Team organisation** (Team v2, QF-2284/QF-2285): the organisation's
//!   own balance accounts and nothing else: the acting member's seat
//!   allowance (D3's), then the allowances of members who share theirs, then
//!   the organisation pool (seats × 1,000 units and 1,500 credits a month,
//!   plus packs bought for the organisation). A seat is spent only inside its
//!   own organisation, and no owner's personal balance is ever charged.
//!
//! The charge order, a member's monthly usage and the organisation cap are
//! owner SQL functions (migrations `20261028000300_organisation_pooled_usage`
//! and `20261029000100_team_allowance_pool`), so the Go request quota and
//! credit paths (tools-go `internal/orgbilling`) read exactly the same
//! definitions. The selection rule (caps, locks, first-that-can-pay) is
//! implemented here and mirrored in Go; the Postgres tests of both languages
//! run the same scenarios.
//!
//! Concurrency (QF-2233, QF-2286). Inside the caller's transaction:
//! 1. the organisation cap lock (`organisation-cap:<orgId>`), then the
//!    member's cap lock (`organisation-member-cap:<orgId>:<userId>`), so two
//!    jobs cannot both pass the organisation's or one member's cap;
//! 2. every pool account's own balance lock, taken in ascending user id order
//!    (deadlock-free between pooled charges), through [`PoolBalance::lock`],
//!    which is the lock each path already takes for a personal charge (for
//!    example `developer-api-quota:<userId>`);
//! 3. the remaining balances read after the locks, and the first owner that
//!    can pay chosen. The caller writes the charge for that owner before its
//!    transaction ends, so two concurrent jobs cannot overdraw one owner.
//!
//! Releases and refunds go back to the owner that was charged because every
//! hold keeps the billing subject in its own `userId` column; settlement
//! never resolves the pool again.

use std::collections::BTreeSet;

/// Re-exported so metered paths implement [`PoolBalance`] without their own
/// dependency.
pub use async_trait::async_trait;

use serde::Serialize;
use sqlx::{PgConnection, PgPool, Row};

use crate::tenancy::{BillingSubject, BillingSubjectSource};

/// The canonical billing subject of the personal tenant: the acting user.
/// [`crate::tenancy::ActiveTenant`] takes its `billing_subject` only from
/// here and [`pool_subject`], so the tenant, the policy audit row of an
/// object acting for its organisation and every charge agree on who pays.
pub fn acting_user_subject(user_id: &str) -> BillingSubject {
    BillingSubject {
        user_id: user_id.to_owned(),
        source: BillingSubjectSource::ActingUser,
    }
}

/// The canonical billing subject drawn from a shared organisation's pool.
/// For the tenant (and the policy audit row of an object acting for its
/// organisation) it is the pool head, the primary owner (position 0 of
/// `wellfriend_organisation_billing_pool`); [`resolve_billing_subject`] charges
/// that owner whenever they can pay the whole charge and builds the same
/// subject for the linked owner it falls back to otherwise, whose hold then
/// names them in its `userId` with the organisation and the actor.
pub fn pool_subject(owner_user_id: &str) -> BillingSubject {
    BillingSubject {
        user_id: owner_user_id.to_owned(),
        source: BillingSubjectSource::OrganisationPool,
    }
}

/// What a metered call spends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Meter {
    /// The one credit balance (`CreditLedger` less held reservations).
    Credits,
    /// Developer API request units.
    RequestUnits,
}

impl Meter {
    /// The `p_meter` argument of the SQL functions.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Credits => "credits",
            Self::RequestUnits => "units",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "credits" => Some(Self::Credits),
            "units" => Some(Self::RequestUnits),
            _ => None,
        }
    }
}

/// One owner of an organisation's pool, in charge order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolOwner {
    pub user_id: String,
    pub position: i32,
}

/// The result of `wellfriend_organisation_billing_pool`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pool {
    /// The caller's own personal organisation.
    Personal,
    /// A shared organisation in which the caller is an active member.
    Shared {
        plan_kind: String,
        owners: Vec<PoolOwner>,
    },
    /// No such active organisation, or the caller is not an active member.
    Denied,
}

/// `wellfriend_organisation_billing_pool(org, actor)`.
pub async fn read_pool(
    conn: &mut PgConnection,
    organisation_id: &str,
    actor_user_id: &str,
) -> Result<Pool, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT user_id, pool_position, organisation_kind, plan_kind \
         FROM wellfriend_organisation_billing_pool($1, $2) ORDER BY pool_position",
    )
    .bind(organisation_id)
    .bind(actor_user_id)
    .fetch_all(&mut *conn)
    .await?;
    let Some(first) = rows.first() else {
        return Ok(Pool::Denied);
    };
    if first.get::<String, _>("organisation_kind") == "personal" {
        return Ok(Pool::Personal);
    }
    let plan_kind: String = first.get("plan_kind");
    Ok(Pool::Shared {
        plan_kind,
        owners: rows
            .iter()
            .map(|row| PoolOwner {
                user_id: row.get("user_id"),
                position: row.get("pool_position"),
            })
            .collect(),
    })
}

/// A member's cap and usage this UTC month.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberUsage {
    pub cap: Option<i64>,
    pub used: i64,
}

impl MemberUsage {
    /// Whether one more charge of `amount` fits under the cap. No cap admits
    /// everything; a cap set below current usage admits nothing.
    pub fn admits(&self, amount: i64) -> bool {
        self.cap
            .is_none_or(|cap| self.used.saturating_add(amount.max(0)) <= cap)
    }

    /// Whether the cap is set and already reached (the usage page's notice).
    pub fn reached(&self) -> bool {
        self.cap.is_some_and(|cap| self.used >= cap)
    }
}

/// `wellfriend_organisation_member_usage(org, user, meter)`.
pub async fn member_usage(
    conn: &mut PgConnection,
    organisation_id: &str,
    user_id: &str,
    meter: Meter,
) -> Result<MemberUsage, sqlx::Error> {
    let row = sqlx::query("SELECT cap, used FROM wellfriend_organisation_member_usage($1, $2, $3)")
        .bind(organisation_id)
        .bind(user_id)
        .bind(meter.as_str())
        .fetch_optional(&mut *conn)
        .await?;
    Ok(match row {
        Some(row) => MemberUsage {
            cap: row.get::<Option<i32>, _>("cap").map(i64::from),
            used: row.get("used"),
        },
        None => MemberUsage { cap: None, used: 0 },
    })
}

/// What a member may still be charged inside the organisation this month:
/// their own cap and the organisation's cap, whichever leaves less, as the
/// member's `(cap, used)` (`wellfriend_organisation_charge_allowance`,
/// QF-2286). The charge paths read this; the Usage page shows
/// [`member_usage`].
pub async fn charge_allowance(
    conn: &mut PgConnection,
    organisation_id: &str,
    user_id: &str,
    meter: Meter,
) -> Result<MemberUsage, sqlx::Error> {
    let row =
        sqlx::query("SELECT cap, used FROM wellfriend_organisation_charge_allowance($1, $2, $3)")
            .bind(organisation_id)
            .bind(user_id)
            .bind(meter.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    Ok(match row {
        Some(row) => MemberUsage {
            cap: row.get("cap"),
            used: row.get("used"),
        },
        None => MemberUsage { cap: None, used: 0 },
    })
}

/// The member cap lock key (shared with Go `orgbilling.memberCapLockKey`).
pub fn member_cap_lock_key(organisation_id: &str, user_id: &str) -> String {
    format!("organisation-member-cap:{organisation_id}:{user_id}")
}

/// The organisation cap lock key (shared with Go `orgbilling.orgCapLockKey`).
pub fn organisation_cap_lock_key(organisation_id: &str) -> String {
    format!("organisation-cap:{organisation_id}")
}

/// Takes the organisation cap lock, then the member cap lock, until the
/// caller's transaction ends.
pub async fn lock_member(
    conn: &mut PgConnection,
    organisation_id: &str,
    user_id: &str,
) -> Result<(), sqlx::Error> {
    for key in [
        organisation_cap_lock_key(organisation_id),
        member_cap_lock_key(organisation_id, user_id),
    ] {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(key)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// The balance a metered path charges. Each path keeps its own lock and its
/// own remaining-balance rule; resolution only orders and chooses.
#[async_trait]
pub trait PoolBalance: Send + Sync {
    /// The lock the path takes before a personal charge of `user_id`.
    async fn lock(&self, conn: &mut PgConnection, user_id: &str) -> Result<(), sqlx::Error>;
    /// What `user_id` can still be charged now, under that lock. `None` when
    /// the owner cannot be charged at all (for example a suspended account).
    async fn remaining(
        &self,
        conn: &mut PgConnection,
        user_id: &str,
    ) -> Result<Option<i64>, sqlx::Error>;
}

/// The resolved charge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Charge {
    /// The user whose balance is charged.
    pub subject: BillingSubject,
    /// The member who acted.
    pub actor_user_id: String,
    /// The shared organisation, `None` for the personal tenant. Attribution
    /// columns are written only when this is set.
    pub organisation_id: Option<String>,
}

impl Charge {
    pub fn personal(actor_user_id: &str) -> Self {
        Self {
            subject: acting_user_subject(actor_user_id),
            actor_user_id: actor_user_id.to_owned(),
            organisation_id: None,
        }
    }

    pub fn is_pooled(&self) -> bool {
        self.organisation_id.is_some()
    }

    /// `actorUserId` to write: the member, only for pooled charges.
    pub fn attributed_actor(&self) -> Option<&str> {
        self.organisation_id
            .as_ref()
            .map(|_| self.actor_user_id.as_str())
    }
}

/// Why a pooled charge was refused.
#[derive(Debug, thiserror::Error)]
pub enum BillingSubjectError {
    /// No owner of the pool can pay the whole charge: the path's usual
    /// insufficient error, naming the organisation pool.
    #[error("the organisation pool cannot cover the charge")]
    PoolInsufficient {
        organisation_id: String,
        meter: Meter,
        /// The largest remaining balance among the owners (for the refusal's
        /// details; never another owner's identity).
        largest_remaining: i64,
    },
    /// `ORGANISATION_MEMBER_CAP_REACHED`.
    #[error("ORGANISATION_MEMBER_CAP_REACHED")]
    MemberCapReached {
        organisation_id: String,
        meter: Meter,
        cap: i64,
        used: i64,
    },
    /// `ORGANISATION_ACCESS_DENIED`: the organisation is not active, or the
    /// caller is no longer an active member (a member removed while their
    /// jobs run: running jobs settle, new charges are refused here).
    #[error("ORGANISATION_ACCESS_DENIED")]
    AccessDenied,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The index of the first owner whose remaining balance covers `amount`.
/// Owners that cannot be charged (`None`) are skipped; nothing is split.
pub fn choose_owner(remaining: &[Option<i64>], amount: i64) -> Option<usize> {
    remaining
        .iter()
        .position(|value| value.is_some_and(|value| value >= amount))
}

/// The billing subject of a pooled charge of `user_id`: a Team organisation's
/// seat allowance account is [`BillingSubjectSource::TeamSeat`], anything
/// else the organisation pool.
async fn pooled_subject(
    conn: &mut PgConnection,
    plan_kind: &str,
    user_id: String,
) -> Result<BillingSubject, sqlx::Error> {
    let seat = plan_kind == "team"
        && sqlx::query_scalar::<_, bool>(
            r#"SELECT EXISTS (SELECT 1 FROM "OrganisationBalanceAccount" WHERE "accountUserId" = $1 AND kind = 'seat')"#,
        )
        .bind(&user_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok(if seat {
        BillingSubject {
            user_id,
            source: BillingSubjectSource::TeamSeat,
        }
    } else {
        pool_subject(&user_id)
    })
}

/// `resolve_billing_subject` (design §4): the user to charge `amount` of
/// `meter` for `actor_user_id` acting in `organisation_id`.
///
/// Must run inside the transaction that writes the charge (it takes
/// transaction-scoped locks). `organisation_id = None` and the caller's own
/// personal organisation return the acting user without any lock or read
/// beyond the pool lookup, so the personal path keeps its existing checks
/// and errors.
pub async fn resolve_billing_subject(
    conn: &mut PgConnection,
    organisation_id: Option<&str>,
    actor_user_id: &str,
    meter: Meter,
    amount: i64,
    balance: &dyn PoolBalance,
) -> Result<Charge, BillingSubjectError> {
    let Some(organisation_id) = organisation_id.filter(|id| !id.is_empty()) else {
        return Ok(Charge::personal(actor_user_id));
    };
    let (plan_kind, owners) = match read_pool(conn, organisation_id, actor_user_id).await? {
        Pool::Personal => return Ok(Charge::personal(actor_user_id)),
        Pool::Denied => return Err(BillingSubjectError::AccessDenied),
        Pool::Shared { plan_kind, owners } => (plan_kind, owners),
    };
    let pooled = |subject: BillingSubject| Charge {
        subject,
        actor_user_id: actor_user_id.to_owned(),
        organisation_id: Some(organisation_id.to_owned()),
    };
    // A free call spends nothing: it is attributed to the head of the pool
    // without a cap or balance check, as a personal free call is admitted.
    if amount <= 0 {
        let head = owners[0].user_id.clone();
        return Ok(pooled(pooled_subject(conn, &plan_kind, head).await?));
    }
    // 1. The organisation's and the member's caps, under their locks.
    lock_member(conn, organisation_id, actor_user_id).await?;
    let usage = charge_allowance(conn, organisation_id, actor_user_id, meter).await?;
    if !usage.admits(amount) {
        return Err(BillingSubjectError::MemberCapReached {
            organisation_id: organisation_id.to_owned(),
            meter,
            cap: usage.cap.unwrap_or(0),
            used: usage.used,
        });
    }
    // 2. Every candidate's balance lock, in ascending id order.
    let mut candidates: Vec<String> = Vec::with_capacity(owners.len());
    for owner in owners {
        if !candidates.contains(&owner.user_id) {
            candidates.push(owner.user_id);
        }
    }
    let ordered: BTreeSet<&String> = candidates.iter().collect();
    for user_id in ordered {
        balance.lock(conn, user_id).await?;
    }
    // 3. The first that can pay the whole charge.
    let mut remaining = Vec::with_capacity(candidates.len());
    for user_id in &candidates {
        remaining.push(balance.remaining(conn, user_id).await?);
    }
    match choose_owner(&remaining, amount) {
        Some(index) => {
            let chosen = candidates[index].clone();
            Ok(pooled(pooled_subject(conn, &plan_kind, chosen).await?))
        }
        None => Err(BillingSubjectError::PoolInsufficient {
            organisation_id: organisation_id.to_owned(),
            meter,
            largest_remaining: remaining
                .iter()
                .flatten()
                .copied()
                .max()
                .unwrap_or(0)
                .max(0),
        }),
    }
}

/// `wellfriend_note_member_cap_reached` in its own short transaction, after a
/// refusal (the refused transaction has rolled back). Best effort: a failure
/// is logged, never turned into a different refusal. The organisation sweep
/// e-mails the member and the owners once per month.
pub async fn note_cap_reached(pool: &PgPool, organisation_id: &str, user_id: &str, meter: Meter) {
    if let Err(error) = sqlx::query("SELECT wellfriend_note_member_cap_reached($1, $2, $3)")
        .bind(organisation_id)
        .bind(user_id)
        .bind(meter.as_str())
        .execute(pool)
        .await
    {
        tracing::warn!(organisation = %organisation_id, error = %error, "[organisations] member cap notice not recorded");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_owner_that_can_pay_is_chosen() {
        // The primary owner first, then linked owners in link order.
        assert_eq!(choose_owner(&[Some(10), Some(50)], 5), Some(0));
        assert_eq!(choose_owner(&[Some(4), Some(50)], 5), Some(1));
        // A charge is never split across owners.
        assert_eq!(choose_owner(&[Some(3), Some(3)], 5), None);
        // Exactly enough pays.
        assert_eq!(choose_owner(&[Some(5)], 5), Some(0));
        // Owners that cannot be charged are skipped.
        assert_eq!(choose_owner(&[None, Some(9)], 5), Some(1));
        assert_eq!(choose_owner(&[], 1), None);
    }

    #[test]
    fn caps() {
        let none = MemberUsage {
            cap: None,
            used: 1_000,
        };
        assert!(none.admits(1_000_000));
        assert!(!none.reached());
        let cap = MemberUsage {
            cap: Some(10),
            used: 8,
        };
        assert!(cap.admits(2));
        assert!(!cap.admits(3));
        assert!(!cap.reached());
        // A cap set below current usage refuses everything.
        let lowered = MemberUsage {
            cap: Some(5),
            used: 8,
        };
        assert!(!lowered.admits(1));
        assert!(lowered.reached());
        // A zero cap refuses everything but a free call.
        let zero = MemberUsage {
            cap: Some(0),
            used: 0,
        };
        assert!(!zero.admits(1));
        assert!(zero.admits(0));
    }

    #[test]
    fn meters_round_trip() {
        for meter in [Meter::Credits, Meter::RequestUnits] {
            assert_eq!(Meter::parse(meter.as_str()), Some(meter));
        }
        assert_eq!(Meter::parse("seats"), None);
        assert_eq!(
            member_cap_lock_key("o1", "u1"),
            "organisation-member-cap:o1:u1"
        );
    }

    #[test]
    fn personal_charge_has_no_attribution() {
        let charge = Charge::personal("u1");
        assert!(!charge.is_pooled());
        assert_eq!(charge.attributed_actor(), None);
        assert_eq!(charge.subject.user_id, "u1");
        assert_eq!(charge.subject.source, BillingSubjectSource::ActingUser);
    }
}
