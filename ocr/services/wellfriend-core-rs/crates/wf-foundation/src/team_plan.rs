//! The Team plan's shared rules (docs/platform/organisations-design.md §3,
//! §4, §5; slice 3, QF-2240..QF-2245).
//!
//! * **Name.** The plan is called exactly [`TEAM_PLAN_NAME`].
//! * **Seats.** 3 to 50 per purchase ([`seats_in_range`]); the buyer is a
//!   seat. The member limit of a Team organisation is seats − 1
//!   ([`member_limit`]) and it may have [`TEAM_OWNER_LIMIT`] owners.
//! * **Price.** The catalog stores the per-seat price **paid** and a discount
//!   percentage (never constants in code; the paid price defaults to the D3
//!   price). The price paid is exact: it is what the Dodo Team product
//!   charges. The list price is derived for display only,
//!   `seat × 100 ÷ (100 − discount)` rounded to the rupee for INR and to
//!   the minor unit otherwise ([`list_from_seat_minor`]); the discount shown
//!   is list − seat (QF-2240).
//! * **Seat holders** (Team v2, QF-2284..QF-2287). A seat gives its holder
//!   D3's features and D3's monthly allowance inside its own organisation
//!   only ([`holds_seat_in`]): the allowance is the organisation's seat
//!   balance account, and each seat adds [`POOL_UNITS_PER_SEAT`] request
//!   units and [`POOL_CREDITS_PER_SEAT`] credits a month to the organisation
//!   pool. Members may share their seat allowance (off by default). Nothing
//!   changes the holder's personal plan. The charge order and the accounts'
//!   limits are owner SQL functions (migration
//!   `20261029000100_team_allowance_pool`), so tools-go reads the same
//!   definition.

use serde::Serialize;
use sqlx::PgConnection;

/// The plan's name, everywhere it is shown.
pub const TEAM_PLAN_NAME: &str = "Team";
/// The catalog SKU and the `PaymentOrderItem.itemType` of Team seats.
pub const TEAM_SEAT_SKU: &str = "team_seat";
/// The fewest seats a purchase may have: the buyer and two more (owner,
/// 2026-10-29).
pub const TEAM_MIN_SEATS: i64 = 3;
/// The most seats a purchase may have.
pub const TEAM_MAX_SEATS: i64 = 50;
/// The most seats an Admin quotation may sell: "Request more seats" is for
/// more than [`TEAM_MAX_SEATS`] (QF-2280).
pub const TEAM_QUOTE_MAX_SEATS: i64 = 1000;
/// Owners in total in a Team organisation (design §4).
pub const TEAM_OWNER_LIMIT: i64 = 5;
/// The support level a Team organisation gets (`wf_support::service_level`).
pub const TEAM_SUPPORT_LEVEL_LABEL: &str = "Urgent";
/// That level's response time: the one wording the level table, the Team
/// card and the organisation's Support page share (release 6, QF-8506).
pub const URGENT_FIRST_REPLY: &str = "First reply within 4 hours, every day";
/// The developer tier whose features and allowance a seat gives inside its
/// organisation.
pub const TEAM_SEAT_TIER: &str = "D3";
/// Request units each seat adds to the organisation pool every month
/// (mirrored by `wellfriend_custom_plan_limits`; QF-2284's guard).
pub const POOL_UNITS_PER_SEAT: i64 = 1000;
/// Credits each seat adds to the organisation pool every month.
pub const POOL_CREDITS_PER_SEAT: i64 = 1500;

/// Whether `seats` is a seat count a purchase may have (3–50).
pub fn seats_in_range(seats: i64) -> bool {
    (TEAM_MIN_SEATS..=TEAM_MAX_SEATS).contains(&seats)
}

/// Whether `seats` is a seat count an Admin quotation may sell (3–1,000).
pub fn quote_seats_in_range(seats: i64) -> bool {
    (TEAM_MIN_SEATS..=TEAM_QUOTE_MAX_SEATS).contains(&seats)
}

/// Invited members a Team organisation may have: every seat but the buyer's.
pub fn member_limit(seats: i64) -> i64 {
    (seats - 1).max(0)
}

/// Minor units per whole unit of a Team currency (INR paise, USD cents).
pub fn minor_factor(currency: &str) -> i64 {
    match currency {
        "JPY" => 1,
        _ => 100,
    }
}

/// The step a derived list price is rounded to, in minor units: the whole
/// rupee for INR, the minor unit (the cent) otherwise.
pub fn list_rounding_minor(currency: &str) -> i64 {
    match currency {
        "INR" => 100,
        _ => 1,
    }
}

/// `numerator ÷ denominator` rounded half up to a multiple of `step`.
fn round_ratio(numerator: i64, denominator: i64, step: i64) -> i64 {
    let unit = denominator * step;
    ((2 * numerator.max(0) + unit) / (2 * unit)) * step
}

/// The list price shown for a seat that costs `seat_minor` after
/// `discount_percent`: `seat × 100 ÷ (100 − discount)`, rounded to the
/// rupee for INR and to the cent for USD. Display only: what is paid is the
/// seat price.
pub fn list_from_seat_minor(seat_minor: i64, discount_percent: i64, currency: &str) -> i64 {
    let keep = 100 - discount_percent.clamp(0, 99);
    round_ratio(seat_minor * 100, keep, list_rounding_minor(currency))
}

/// The seat price of a catalog saved in the old form (a list price): the list
/// less the discount, rounded the same way. Reads old `listInrMinor` /
/// `listUsdMinor` entries; new entries store the seat price.
pub fn seat_from_list_minor(list_minor: i64, discount_percent: i64, currency: &str) -> i64 {
    let keep = 100 - discount_percent.clamp(0, 100);
    round_ratio(list_minor * keep, 100, list_rounding_minor(currency))
}

/// `₹1,259` or `$15.99`: an amount for e-mails and admin text, whole units
/// without decimals (QF-5846: the symbol, rupees in the Indian grouping,
/// every other currency in thousands; an unknown currency keeps its code).
pub fn money(amount_minor: i64, currency: &str) -> String {
    let factor = minor_factor(currency).unsigned_abs();
    let negative = amount_minor < 0;
    let value = amount_minor.unsigned_abs();
    let whole = value / factor;
    let fraction = value % factor;
    let digits = whole.to_string();
    let indian = currency.eq_ignore_ascii_case("INR");
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        let left = digits.len() - index;
        let comma = if indian { left == 3 || (left > 3 && (left - 3).is_multiple_of(2)) } else { left.is_multiple_of(3) };
        if index > 0 && comma {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let sign = if negative { "-" } else { "" };
    let prefix = match currency.to_ascii_uppercase().as_str() {
        "INR" => "₹".to_owned(),
        "USD" => "$".to_owned(),
        "EUR" => "€".to_owned(),
        other => format!("{other} "),
    };
    if fraction == 0 || factor == 1 {
        format!("{sign}{prefix}{grouped}")
    } else {
        format!("{sign}{prefix}{grouped}.{fraction:02}")
    }
}

/// A seat's price as the catalog states it: list, discount and what is paid.
/// `unit_price_minor` (the seat price paid) is exact; the list price and the
/// discount amount are derived from it for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeatPrice {
    pub list_unit_minor: i64,
    pub discount_percent: i64,
    pub discount_unit_minor: i64,
    pub unit_price_minor: i64,
}

impl SeatPrice {
    /// The price of a seat that costs exactly `seat_minor` after
    /// `discount_percent`.
    pub fn from_seat(seat_minor: i64, discount_percent: i64, currency: &str) -> Self {
        let list = list_from_seat_minor(seat_minor, discount_percent, currency);
        Self::stored(list, discount_percent, seat_minor)
    }

    /// A price as it was recorded (an order preview or a Team plan row): the
    /// recorded seat price is what was charged and is never recomputed.
    pub fn stored(list_unit_minor: i64, discount_percent: i64, seat_minor: i64) -> Self {
        let list = list_unit_minor.max(seat_minor);
        Self {
            list_unit_minor: list,
            discount_percent,
            discount_unit_minor: list - seat_minor,
            unit_price_minor: seat_minor,
        }
    }

    /// Totals for `seats`: (list subtotal, discount, after discount). The
    /// last is exactly seat price × seats, what Dodo charges.
    pub fn totals(&self, seats: i64) -> (i64, i64, i64) {
        (
            self.list_unit_minor * seats,
            self.discount_unit_minor * seats,
            self.unit_price_minor * seats,
        )
    }
}

/// What a seat-count change does (design §5): more seats are bought now
/// (prorated by Dodo), fewer take effect at renewal and never below the
/// seats already assigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatChange {
    /// `TEAM_SEATS_OUT_OF_RANGE`.
    OutOfRange,
    /// `TEAM_SEATS_BELOW_ASSIGNED`.
    BelowAssigned { assigned: i64 },
    /// The same as the current seats with no pending reduction: nothing to do.
    Unchanged,
    /// Seats added now (prorated); clears any pending reduction.
    Add { from: i64, to: i64 },
    /// Seats removed at renewal.
    ReduceAtRenewal { from: i64, to: i64 },
    /// Withdraws a pending reduction (the requested count is the current one).
    CancelReduction,
}

pub fn seat_change(
    current: i64,
    pending: Option<i64>,
    assigned: i64,
    requested: i64,
) -> SeatChange {
    if !seats_in_range(requested) {
        return SeatChange::OutOfRange;
    }
    if requested < assigned {
        return SeatChange::BelowAssigned { assigned };
    }
    match requested.cmp(&current) {
        std::cmp::Ordering::Greater => SeatChange::Add {
            from: current,
            to: requested,
        },
        std::cmp::Ordering::Less => SeatChange::ReduceAtRenewal {
            from: current,
            to: requested,
        },
        std::cmp::Ordering::Equal if pending.is_some() => SeatChange::CancelReduction,
        std::cmp::Ordering::Equal => SeatChange::Unchanged,
    }
}

/// The live-seat predicate of `wellfriend_team_seat_holder` and
/// `wellfriend_team_seat_in` (migration `20261028000400`), for `m`: an
/// active membership with an assigned seat, in an active shared organisation
/// of plan kind `team` whose Team plan is ending and still inside its paid
/// period, or active and at most [`RENEWAL_GRACE_DAYS`] past it. Rust reads the tables with exactly this predicate (the
/// runtime role may read them, and databases materialised from the Prisma
/// models alone keep working); tools-go calls the functions. The Postgres
/// test `team_seat_rust_and_sql_agree` keeps the two equal.
pub const LIVE_SEAT_SQL: &str = r#"m.status = 'active' AND m."seatAssigned"
  AND EXISTS (SELECT 1 FROM "Organisation" o JOIN "OrganisationTeamPlan" t ON t."organisationId" = o.id
              WHERE o.id = m."organisationId" AND o.kind = 'shared' AND o.status = 'active'
                AND o."planKind" = 'team'
                AND (t.status = 'active' AND t."currentPeriodEnd" + interval '3 days' > timezone('UTC', clock_timestamp())
                     OR t.status = 'ending' AND t."currentPeriodEnd" > timezone('UTC', clock_timestamp())))"#;

/// Days a renewing Team plan keeps its seats after its period end while the
/// renewal payment arrives (the subscription grace period).
pub const RENEWAL_GRACE_DAYS: i64 = 3;

/// Whether the user holds an assigned seat of this organisation's live Team
/// plan (a seat counts only inside its own organisation).
pub async fn holds_seat_in(
    conn: &mut PgConnection,
    organisation_id: &str,
    user_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(&format!(
        r#"SELECT EXISTS (SELECT 1 FROM "Membership" m
             WHERE m."organisationId" = $1 AND m."userId" = $2 AND {LIVE_SEAT_SQL})"#
    ))
    .bind(organisation_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await
}

// ---- r54 (QF-4150..QF-4152): a seat's D3 inside its own organisation ----
//
// QF-2287 made the seat an organisation allowance and left every plan gate on
// the personal plan, so a seated member acting in their Team organisation was
// still refused D3 tools, D3 upload limits and the D3 developer gates. The
// rule now: a request that acts in an organisation (the `wf_org` selection of
// a browser session, an organisation API key, a stored job's organisation)
// resolves its plan with [`plan_access_in`], which raises the personal plan to
// [`TEAM_SEAT_TIER`] (consumer [`SEAT_CUSTOMER_LEVEL`]) exactly when the user
// holds a live seat there ([`LIVE_SEAT_SQL`]). The personal tenant, another
// organisation and a removed or unseated member keep the personal plan; the
// check is read on every admission, so removing a seat applies to the next
// request while running jobs settle on the holds they already took.

/// The consumer level a live seat gives inside its organisation (D3's).
pub const SEAT_CUSTOMER_LEVEL: &str = "PRO";

fn customer_rank(plan: &str) -> u8 {
    match plan {
        "PRO" => 2,
        "PLUS" => 1,
        _ => 0,
    }
}

/// `(customer, developer)` raised to what a seat gives, never lowered: a D3
/// or custom-plan account keeps its own values.
pub fn raise_to_seat(customer: &str, developer: &str) -> (String, String) {
    let customer = if customer_rank(SEAT_CUSTOMER_LEVEL) > customer_rank(customer) {
        SEAT_CUSTOMER_LEVEL
    } else {
        customer
    };
    let developer = crate::plan::highest_developer_plan([developer, TEAM_SEAT_TIER]);
    (customer.to_owned(), developer)
}

/// [`raise_to_seat`] on a resolved [`crate::plan::PlanAccess`].
pub fn raise_access_to_seat(access: &mut crate::plan::PlanAccess) {
    let (customer, developer) = raise_to_seat(&access.customer_plan, &access.developer_plan);
    access.customer_plan = customer;
    access.developer_plan = developer;
    access.highest_developer_plan =
        crate::plan::highest_developer_plan([access.highest_developer_plan.as_str(), TEAM_SEAT_TIER]);
}

/// The organisation `selector` names when `user_id` holds a live seat of its
/// Team plan there, else `None` (no selector, the personal organisation,
/// another organisation, no seat, an ended plan, a suspended organisation).
pub async fn seat_in_selection(
    conn: &mut PgConnection,
    selector: Option<&crate::tenancy::OrgSelector>,
    user_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    use crate::tenancy::OrgSelector;
    let Some(selector) = selector else {
        return Ok(None);
    };
    let (value, column) = match selector {
        OrgSelector::PublicId(value) => (value.as_str(), r#"x."publicId""#),
        OrgSelector::OrganisationId(value) => (value.as_str(), "x.id"),
    };
    if value.is_empty() || value.len() > 64 || user_id.is_empty() {
        return Ok(None);
    }
    sqlx::query_scalar(&format!(
        r#"SELECT x.id FROM "Organisation" x
             JOIN "Membership" m ON m."organisationId" = x.id AND m."userId" = $2
           WHERE {column} = $1 AND {LIVE_SEAT_SQL} LIMIT 1"#
    ))
    .bind(value)
    .bind(user_id)
    .fetch_optional(conn)
    .await
}

/// [`seat_in_selection`] for an organisation row id (an API key's or a stored
/// job's organisation).
pub async fn seat_in_organisation(
    conn: &mut PgConnection,
    organisation_id: Option<&str>,
    user_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    match organisation_id.filter(|id| !id.is_empty()) {
        Some(id) => {
            let selector = crate::tenancy::OrgSelector::named(id);
            seat_in_selection(conn, Some(&selector), user_id).await
        }
        None => Ok(None),
    }
}

/// A plan resolved for the tenant a request acts in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatPlanAccess {
    pub access: crate::plan::PlanAccess,
    /// The organisation whose live seat raised the plan, if one did.
    pub seat_organisation_id: Option<String>,
}

/// The one tenant-aware plan resolution (r54): the personal plan
/// ([`crate::plan::read_timed_plan_access_tx`]) raised to the seat's D3 when
/// `selector` names an organisation in which the user holds a live seat.
pub async fn plan_access_in(
    conn: &mut PgConnection,
    user_id: &str,
    selector: Option<&crate::tenancy::OrgSelector>,
    at: chrono::NaiveDateTime,
) -> Result<SeatPlanAccess, crate::plan::PlanError> {
    let mut access = crate::plan::read_timed_plan_access_tx(&mut *conn, user_id, at).await?;
    let seat_organisation_id = seat_in_selection(&mut *conn, selector, user_id).await?;
    if seat_organisation_id.is_some() {
        raise_access_to_seat(&mut access);
    }
    Ok(SeatPlanAccess {
        access,
        seat_organisation_id,
    })
}

/// [`plan_access_in`] on a pool connection.
pub async fn plan_access_in_pool(
    pool: &sqlx::PgPool,
    user_id: &str,
    selector: Option<&crate::tenancy::OrgSelector>,
    at: chrono::NaiveDateTime,
) -> Result<SeatPlanAccess, crate::plan::PlanError> {
    let mut conn = pool.acquire().await?;
    plan_access_in(&mut conn, user_id, selector, at).await
}

/// The organisation of `user`'s own selection (its `wf_org` cookie or its
/// key's organisation) when they hold a live seat there.
pub async fn seat_of_user(
    pool: &sqlx::PgPool,
    user: &crate::identity::CurrentUser,
) -> Result<Option<String>, sqlx::Error> {
    let selector = user.tenant_selection.selector(None);
    let mut conn = pool.acquire().await?;
    seat_in_selection(&mut conn, selector.as_ref(), &user.id).await
}

// ---- release 6 (QF-8500): the organisation premium features ----
//
// Shared approval rules, the billing role, shared link presets, branding on
// links and signing pages, the full audit log with export and priority
// support are the Team plan's. Every server check asks the one predicate
// below: an active shared organisation on a live Team plan (the seat rule of
// `wellfriend_team_plan_live`) or on a custom plan. Plain SQL, so databases
// materialised from the Prisma models alone answer the same.

/// `o` is an active shared organisation whose Team features are on.
pub const TEAM_FEATURES_SQL: &str = r#"o.kind = 'shared' AND o.status = 'active'
  AND (o."planKind" = 'custom'
       OR o."planKind" = 'team' AND EXISTS (SELECT 1 FROM "OrganisationTeamPlan" t WHERE t."organisationId" = o.id
            AND (t.status = 'active' AND t."currentPeriodEnd" + interval '3 days' > timezone('UTC', clock_timestamp())
                 OR t.status = 'ending' AND t."currentPeriodEnd" > timezone('UTC', clock_timestamp()))))"#;

/// Whether the organisation (its row id) has the Team features: an active
/// shared organisation on a live Team plan or a custom plan. A personal,
/// standard, suspended or unknown organisation answers `false`.
pub async fn team_features_live<'e, E>(executor: E, organisation_id: &str) -> Result<bool, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    sqlx::query_scalar(&format!(
        r#"SELECT EXISTS (SELECT 1 FROM "Organisation" o WHERE o.id = $1 AND {TEAM_FEATURES_SQL})"#
    ))
    .bind(organisation_id)
    .fetch_one(executor)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_features_need_a_live_team_or_custom_plan() {
        assert!(TEAM_FEATURES_SQL.contains(r#"o."planKind" = 'custom'"#));
        assert!(TEAM_FEATURES_SQL.contains("o.kind = 'shared' AND o.status = 'active'"));
        // The same live rule as the seats.
        assert!(LIVE_SEAT_SQL.contains("t.status = 'ending' AND t.\"currentPeriodEnd\" > timezone('UTC', clock_timestamp())"));
        assert!(TEAM_FEATURES_SQL.contains("t.status = 'ending' AND t.\"currentPeriodEnd\" > timezone('UTC', clock_timestamp())"));
    }

    #[test]
    fn seat_range_is_three_to_fifty() {
        assert!(!seats_in_range(1));
        assert!(!seats_in_range(2));
        assert!(seats_in_range(3));
        assert!(seats_in_range(50));
        assert!(!seats_in_range(51));
        assert!(quote_seats_in_range(51) && quote_seats_in_range(1000));
        assert!(!quote_seats_in_range(2) && !quote_seats_in_range(1001));
        assert!(!seats_in_range(0));
        assert_eq!(member_limit(2), 1);
        assert_eq!(member_limit(50), 49);
    }

    #[test]
    fn the_seat_price_paid_is_exact_and_the_list_price_is_derived() {
        // D3 is ₹1,259: list ₹1,399 (to the rupee), discount ₹140, pay ₹1,259.
        let inr = SeatPrice::from_seat(125_900, 10, "INR");
        assert_eq!(inr.list_unit_minor, 139_900);
        assert_eq!(inr.discount_unit_minor, 14_000);
        assert_eq!(inr.unit_price_minor, 125_900);
        assert_eq!(inr.totals(3), (419_700, 42_000, 377_700));
        // D3 is $15.39: list $17.10 (to the cent), discount $1.71, pay
        // $15.39. The old list-first rule rounded this seat to $15.00.
        let usd = SeatPrice::from_seat(1_539, 10, "USD");
        assert_eq!(usd.list_unit_minor, 1_710);
        assert_eq!(usd.discount_unit_minor, 171);
        assert_eq!(usd.unit_price_minor, 1_539);
        assert_eq!(usd.totals(10).2, 15_390);
        // The discount is a stored value, not a constant.
        assert_eq!(
            SeatPrice::from_seat(7_500, 25, "USD").list_unit_minor,
            10_000
        );
        assert_eq!(
            SeatPrice::from_seat(10_000, 0, "USD").discount_unit_minor,
            0
        );
        // A recorded price is kept as charged.
        assert_eq!(SeatPrice::stored(139_900, 10, 125_900), inr);
    }

    #[test]
    fn old_list_prices_convert_back_to_the_seat_price() {
        assert_eq!(seat_from_list_minor(139_900, 10, "INR"), 125_900);
        assert_eq!(seat_from_list_minor(1_710, 10, "USD"), 1_539);
        assert_eq!(seat_from_list_minor(1_800, 0, "USD"), 1_800);
        assert_eq!(list_from_seat_minor(1_539, 0, "USD"), 1_539);
    }

    #[test]
    fn money_reads_naturally() {
        assert_eq!(money(125_900, "INR"), "₹1,259");
        assert_eq!(money(1_599, "USD"), "$15.99");
        assert_eq!(money(100_000_000, "INR"), "₹10,00,000");
        assert_eq!(money(11_800_000, "INR"), "₹1,18,000");
        assert_eq!(money(123_456_700, "USD"), "$1,234,567");
        assert_eq!(money(5, "USD"), "$0.05");
        assert_eq!(money(-1_000, "USD"), "-$10");
    }

    #[test]
    fn list_prices_round_to_the_rupee_and_the_cent() {
        assert_eq!(list_rounding_minor("INR"), 100);
        assert_eq!(list_rounding_minor("USD"), 1);
        // 1,000 ÷ 0.7 = 1,428.57…: ₹14.29 rounds to ₹14, $14.2857 to $14.29.
        assert_eq!(list_from_seat_minor(1_000, 30, "INR"), 1_400);
        assert_eq!(list_from_seat_minor(1_000, 30, "USD"), 1_429);
        assert_eq!(list_from_seat_minor(0, 10, "USD"), 0);
    }

    #[test]
    fn seat_changes() {
        assert_eq!(seat_change(5, None, 3, 1), SeatChange::OutOfRange);
        assert_eq!(seat_change(5, None, 3, 51), SeatChange::OutOfRange);
        assert_eq!(
            seat_change(5, None, 4, 3),
            SeatChange::BelowAssigned { assigned: 4 }
        );
        assert_eq!(
            seat_change(5, None, 4, 8),
            SeatChange::Add { from: 5, to: 8 }
        );
        assert_eq!(
            seat_change(5, None, 2, 3),
            SeatChange::ReduceAtRenewal { from: 5, to: 3 }
        );
        assert_eq!(seat_change(5, Some(3), 2, 5), SeatChange::CancelReduction);
        assert_eq!(seat_change(5, None, 2, 5), SeatChange::Unchanged);
    }
}
