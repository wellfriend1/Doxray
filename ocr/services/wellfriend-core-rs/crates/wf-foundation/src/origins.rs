//! Public URLs from the environment, with the variable precedence of the
//! TypeScript readers (`src/backend/integrations/platform/runtime.ts`,
//! `src/lib/email/templates.ts`, `documentEmbedAppOrigin`). Every crate reads
//! them here, so each precedence chain lives once.

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// `process.env.APP_URL || process.env.BETTER_AUTH_URL ||
/// process.env.NEXT_PUBLIC_APP_URL` (raw).
pub fn app_url() -> Option<String> {
    ["APP_URL", "BETTER_AUTH_URL", "NEXT_PUBLIC_APP_URL"]
        .into_iter()
        .find_map(env)
}

/// `process.env.APP_URL || process.env.NEXT_PUBLIC_APP_URL` (raw): the billing
/// chain of `recurringApplicationUrl()` (`src/backend/integrations/billing/runtime.ts`)
/// and the official-invoice link of `src/lib/billing-emails.ts`.
pub fn billing_app_url() -> Option<String> {
    ["APP_URL", "NEXT_PUBLIC_APP_URL"].into_iter().find_map(env)
}

/// `process.env.APP_URL || process.env.NEXT_PUBLIC_APP_URL ||
/// process.env.BETTER_AUTH_URL` (raw): the payment-method return base of
/// `src/lib/billing-routes/subscription-payment-method.ts`.
pub fn payment_method_app_url() -> Option<String> {
    ["APP_URL", "NEXT_PUBLIC_APP_URL", "BETTER_AUTH_URL"]
        .into_iter()
        .find_map(env)
}

/// `process.env.NEXT_PUBLIC_APP_URL || process.env.BETTER_AUTH_URL` (raw):
/// the development origin of embeds.
pub fn development_app_url() -> Option<String> {
    ["NEXT_PUBLIC_APP_URL", "BETTER_AUTH_URL"]
        .into_iter()
        .find_map(env)
}

/// `new URL(raw).origin`; `None` where `new URL` throws.
pub fn origin_of(raw: &str) -> Option<String> {
    url::Url::parse(raw)
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

/// `configuredPublicAppOrigin()`: the origin of [`app_url`]. `None` when unset
/// or not a URL (where `new URL(raw)` would throw).
pub fn public_app_origin() -> Option<String> {
    app_url().as_deref().and_then(origin_of)
}

/// `configuredPlatformPublicOrigin()`: the trimmed
/// `WELLFRIEND_PLATFORM_PUBLIC_ORIGIN`, or `None` when unset or blank.
pub fn platform_public_origin() -> Option<String> {
    std::env::var("WELLFRIEND_PLATFORM_PUBLIC_ORIGIN")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The Documents host's reviewed browser-mutation surface
/// (`DOCUMENTS_MUTATION_EXACT_PATHS` and `DOCUMENTS_MUTATION_PATH_PREFIXES` in
/// `src/lib/http/same-origin.ts`). The edge, `wf-auth` and `wf-s3-support`
/// all read this one list, so a Documents page's mutation is admitted or
/// refused alike on every layer (QF-2148).
pub const DOCUMENTS_MUTATION_EXACT_PATHS: [&str; 26] = [
    "/api/auth/check-password-reuse",
    "/api/auth/consent/intent",
    "/api/auth/email-otp/check-verification-otp",
    "/api/auth/email-otp/reset-password",
    "/api/auth/email-otp/send-verification-otp",
    "/api/auth/native/google",
    "/api/auth/native/google/two-factor",
    "/api/auth/otp/request",
    "/api/auth/security/login-attempt",
    "/api/auth/security/login-otp",
    "/api/auth/sign-out",
    "/api/auth/signup/initiate",
    "/api/auth/signup/verify",
    "/api/auth/two-factor/send-otp",
    "/api/auth/two-factor/verify-backup-code",
    "/api/auth/two-factor/verify-otp",
    "/api/auth/two-factor/verify-totp",
    // The Documents settings AI processing agreement (QF-2148).
    "/api/user/ai-processing",
    // QF-2825: the central account pages (/dashboard/account/**, /legal/accept)
    // are Documents console pages now, so their own mutations are admitted
    // here, path by path: Wellfriend ID security (authenticator, password
    // enrolment, social sign-in links), the profile image and terms acceptance.
    "/api/auth/link-social",
    "/api/auth/password/enroll",
    "/api/auth/two-factor/disable",
    "/api/auth/two-factor/enable",
    "/api/auth/two-factor/generate-backup-codes",
    "/api/user/avatar",
    "/api/user/legal/accept",
    // The profile page removes its own picture (r54, QF-4182).
    "/api/user/picture",
];

pub const DOCUMENTS_MUTATION_PATH_PREFIXES: [&str; 26] = [
    "/api/auth/sign-in/",
    "/api/billing/",
    "/api/dashboard/",
    "/api/document-platform/",
    "/api/documents/",
    "/api/esign/",
    "/api/legal/cookie-consent",
    "/api/products/documents/",
    "/api/signing-requests/",
    "/api/tools/",
    "/api/platform-v2/",
    "/api/v2/",
    "/api/customer-failures",
    "/api/observability/",
    "/api/user/api-keys",
    "/api/contact/",
    "/api/auth/login-otp-requirement",
    "/api/auth/precheck",
    // Documents support and the processing dock post from Documents pages (QF-2148).
    "/api/support/tickets/",
    "/api/processing/activities/",
    // Shared organisations: the dashboard switcher, organisation pages and the
    // invitation page post from Documents pages (QF-2204).
    "/api/organisations/",
    // The public tools, Compress and OCR pages (and the dashboard Studio and
    // OCR workspaces) run on the Documents host and post runs, cancels,
    // compressions and OCR jobs with the signed-in session (QF-2661).
    "/api/studio/v1/",
    "/api/compress/v1/",
    "/api/ocr/v1/",
    // QF-2825: the account pages' profile, username, password, sign-in
    // provider, session and closure calls (src/components/dashboard/account-api-client.ts).
    "/api/user/account/",
    // r60 (QF-5371, QF-5374): the Startup Program page applies and redeems
    // from the product site.
    "/api/startup-program/",
];

/// Whether a cookie-authenticated mutation of `path` is admitted from the
/// Documents origin.
pub fn documents_mutation_path(path: &str) -> bool {
    DOCUMENTS_MUTATION_EXACT_PATHS.contains(&path)
        || DOCUMENTS_MUTATION_PATH_PREFIXES
            .iter()
            .any(|prefix| path == prefix.trim_end_matches('/') || path.starts_with(prefix))
}

/// Security assessment 2026-11-10 WF-136 (QF-4960): embedded document frames
/// (the viewer at `/embed/{sessionId}` and the editor at
/// `/editor-embed/{sessionId}`) live on their own cookie-less origin, apart
/// from the signed-in product on wellfriend.dev (and the legacy
/// documents.wellfriend.dev host, which redirects there since r60).
pub const EMBED_HOST: &str = "embed.wellfriend.dev";
pub const EMBED_ORIGIN: &str = "https://embed.wellfriend.dev";

/// The address of an embed frame (`path` starts with `/` and may carry a
/// fragment): on [`EMBED_ORIGIN`] in production, same-origin (the path alone)
/// in development and tests, where only one local origin exists.
pub fn embed_frame_url(production: bool, path: &str) -> String {
    if production {
        format!("{EMBED_ORIGIN}{path}")
    } else {
        path.to_owned()
    }
}

/// A document frame page: `/embed/{id}` or `/editor-embed/{id}` (exactly one
/// segment after the prefix, so the TOOL frame `/embed/tool/{id}` is not one).
pub fn is_embed_frame_path(path: &str) -> bool {
    ["/embed/", "/editor-embed/"].iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
    })
}

/// Everything the embed origin serves: the two frame pages, their public
/// bearer-token APIs and the static scripts and styles the frames load.
pub fn embed_origin_path(path: &str) -> bool {
    const PREFIXES: [&str; 3] = [
        "/api/document-platform/public/embeds/",
        "/api/document-platform/public/editor-embeds/",
        "/sdk/pdf-runtime/",
    ];
    const FILES: [&str; 5] = [
        "/sdk/wellfriend-document-embed.v1.css",
        "/sdk/wellfriend-document-embed-viewer.v1.js",
        "/sdk/wellfriend-document-embed-editor.v1.css",
        "/sdk/wellfriend-document-embed-editor.v1.js",
        "/sdk/wellfriend-native-pdf-canvas.v1.js",
    ];
    is_embed_frame_path(path)
        || FILES.contains(&path)
        || PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix) && path.len() > prefix.len())
}

#[cfg(test)]
mod tests {
    use super::documents_mutation_path;
    use super::{embed_frame_url, embed_origin_path, is_embed_frame_path};

    #[test]
    fn embed_frames_live_on_the_embed_origin_in_production_only() {
        // QF-4960 (WF-136).
        assert_eq!(
            embed_frame_url(true, "/embed/es_1#token=t"),
            "https://embed.wellfriend.dev/embed/es_1#token=t"
        );
        assert_eq!(
            embed_frame_url(false, "/editor-embed/ee_1#token=t"),
            "/editor-embed/ee_1#token=t"
        );
        assert!(is_embed_frame_path("/embed/es_1"));
        assert!(is_embed_frame_path("/editor-embed/ee_1"));
        for path in ["/embed", "/embed/", "/embed/tool/temb_1", "/editor-embed/a/b", "/embedx/a"] {
            assert!(!is_embed_frame_path(path), "{path}");
        }
        for path in [
            "/embed/es_1",
            "/api/document-platform/public/embeds/es_1/manifest",
            "/api/document-platform/public/editor-embeds/ee_1/transactions",
            "/sdk/wellfriend-document-embed-viewer.v1.js",
            "/sdk/pdf-runtime/6.2.108/pdf.min.mjs",
        ] {
            assert!(embed_origin_path(path), "{path}");
        }
        for path in [
            "/",
            "/dashboard",
            "/api/auth/get-session",
            "/api/document-platform/embeds/sessions",
            "/sdk/wellfriend-document-embed.v1.js",
            "/embed/tool/temb_1",
            "/sdk/pdf-runtime/",
            "/_next/static/x.js",
        ] {
            assert!(!embed_origin_path(path), "{path}");
        }
    }

    #[test]
    fn documents_pages_mutations_are_admitted_and_others_are_not() {
        // QF-2148: the Documents settings AI agreement, Documents support and the
        // processing dock post from Documents pages.
        for path in [
            "/api/user/ai-processing",
            "/api/support/tickets",
            "/api/support/tickets/t1/messages",
            "/api/processing/activities/a1",
            "/api/processing/activities/a1/retry",
            "/api/user/api-keys/k1",
            "/api/organisations",
            "/api/organisations/active",
            "/api/organisations/invitations/accept",
            // QF-2661: signed-in tool runs, cancels and OCR jobs.
            "/api/studio/v1/runs",
            "/api/studio/v1/runs/srun_1/cancel",
            "/api/ocr/v1/jobs",
            "/api/ocr/v1/jobs/ocrjob_1/cancel",
            "/api/compress/v1/compressions",
            // QF-2825: the central account pages are Documents console pages.
            "/api/auth/password/enroll",
            "/api/auth/two-factor/enable",
            "/api/auth/two-factor/disable",
            "/api/auth/two-factor/generate-backup-codes",
            "/api/auth/link-social",
            "/api/user/account",
            "/api/user/account/password",
            "/api/user/account/sessions/s1",
            "/api/user/avatar",
            "/api/user/legal/accept",
            "/api/user/picture",
        ] {
            assert!(documents_mutation_path(path), "{path}");
        }
        // Employee, admin and unlisted families stay refused (QF-751, QF-1810).
        for path in [
            "/api/user/accountx",
            "/api/user/avatarx",
            "/api/auth/two-factor/enablex",
            "/api/auth/delete-user",
            "/api/workspace/leave",
            "/api/employee-access/performance/self-review",
            "/api/admin/support/tickets",
            "/api/user/ai-processing/x",
            "/api/support/ticketsx",
            "/api/processing/activitiesx",
            "/api/studio/v1x",
            "/api/ocr/v10/jobs",
            "/api/compress/v1x",
        ] {
            assert!(!documents_mutation_path(path), "{path}");
        }
    }
}
