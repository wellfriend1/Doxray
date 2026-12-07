//! QF-4101: the one customer email of a plan change.
//!
//! A plan the owner set up for one account (a `CustomPlan` attached in Admin ›
//! Billing) and a plan granted from the catalogue in Customer 360 (`plan`,
//! `developer-tier`, `revoke-plan-grant`) used to send two different emails:
//! "Your custom plan … is set up" under a Billing eyebrow, and "Your Wellfriend
//! plan has changed" under an Account eyebrow. Both now render here, so the
//! same change reads the same, and no customer ever reads the word "custom".

use super::ui::{self, Tone};
use super::{Email, Rendered, render};

/// What happened to the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanChange {
    /// A plan now applies (set up or granted).
    Started,
    /// The team ended a plan before its end date.
    Removed,
    /// A plan reached its end date.
    Ended,
}

/// One plan change, everything the email shows.
#[derive(Debug, Clone)]
pub struct PlanNotice<'a> {
    pub name: Option<&'a str>,
    /// The plan's name as the customer knows it.
    pub plan: &'a str,
    pub change: PlanChange,
    /// Extra facts (starts, ends, credits…), shown after the plan row.
    pub rows: &'a [(&'a str, &'a str)],
    pub account_email: &'a str,
    pub customer_id: &'a str,
    /// When it changed, already formatted for the reader.
    pub changed: &'a str,
    /// The team's note (shown as such when not empty).
    pub reason: &'a str,
    /// Where "View your plan" goes.
    pub action_url: &'a str,
}

/// The subject of a change: fixed per kind, so both paths share it.
pub fn plan_subject(change: PlanChange) -> &'static str {
    match change {
        PlanChange::Started => "Your Wellfriend plan has changed",
        PlanChange::Removed | PlanChange::Ended => "Your Wellfriend plan has ended",
    }
}

/// `(subject, rendered)` of one plan change.
pub fn plan_notice(notice: &PlanNotice<'_>) -> (&'static str, Rendered) {
    let plan = notice.plan;
    let (lead, follow, preheader, plan_label) = match notice.change {
        PlanChange::Started => (
            format!("We've moved your account to the {plan} plan. Its limits apply from the start date below."),
            "Your credits, request units, rate limits and support level now follow this plan. You won't be charged for this change.",
            format!("You're now on the {plan} plan."),
            "New plan",
        ),
        PlanChange::Removed => (
            format!("We've ended the {plan} plan on your account early, so it's back on its usual plan."),
            "No payment or subscription was cancelled, and any other plan or benefit you have stays as it is.",
            "Your account is back on its usual plan.".to_owned(),
            "Plan that ended",
        ),
        PlanChange::Ended => (
            format!("The {plan} plan on your account reached its end date, so it's back on its usual plan."),
            "No payment or subscription was cancelled. To continue on this plan, reply to this email and our team will send you a quotation.",
            "Your account is back on its usual plan.".to_owned(),
            "Plan that ended",
        ),
    };
    let mut rows: Vec<(&str, &str)> = vec![(plan_label, plan)];
    rows.extend(notice.rows.iter().copied());
    rows.push(("Account", notice.account_email));
    rows.push(("Changed", notice.changed));
    let body = [
        ui::greeting(notice.name),
        ui::paragraph(&lead),
        ui::details(&rows),
        ui::notice(if notice.change == PlanChange::Started { Tone::Success } else { Tone::Neutral }, None, follow),
        ui::team_note(notice.reason),
        ui::small("Questions about this change? Reply to this email."),
    ]
    .concat();
    let subject = plan_subject(notice.change);
    let rendered = render(&Email {
        title: subject,
        preheader: Some(&preheader),
        eyebrow: "Account",
        theme: Some(super::Theme::Transactional),
        body_html: &body,
        action_url: Some(notice.action_url),
        action_label: Some("View your plan"),
        footer_note: Some("You received this email because the plan on your Wellfriend account changed."),
        ..Default::default()
    });
    (subject, rendered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(change: PlanChange) -> PlanNotice<'static> {
        PlanNotice {
            name: Some("<b>Ada</b>"),
            plan: "<i>Studio</i>",
            change,
            rows: &[("Ends", "1 January 2027")],
            account_email: "ada@example.test",
            customer_id: "WF-CUST-0000001",
            changed: "15 November 2026, 10:00 IST",
            reason: "",
            action_url: "https://wellfriend.dev/dashboard/billing/subscription",
        }
    }

    #[test]
    fn every_plan_change_reads_the_same_way_and_never_says_custom() {
        for change in [PlanChange::Started, PlanChange::Removed, PlanChange::Ended] {
            let (subject, rendered) = plan_notice(&notice(change));
            // "customer" (Customer ID) is fine; "custom" on its own is not.
            let custom = |text: &str| text.to_lowercase().replace("customer", "").contains("custom");
            assert!(!custom(subject));
            assert!(!custom(&rendered.html), "{change:?}");
            assert!(!custom(&rendered.text), "{change:?}");
            assert!(rendered.html.contains("&lt;i&gt;Studio&lt;/i&gt;") && !rendered.html.contains("<i>Studio"), "escaped");
            assert!(!rendered.text.contains("WF-CUST-0000001"), "QF-5845: no customer ID");
        }
        // The same notice renders the same bytes (no clock, no random id).
        assert_eq!(plan_notice(&notice(PlanChange::Started)).1.html, plan_notice(&notice(PlanChange::Started)).1.html);
    }
}
