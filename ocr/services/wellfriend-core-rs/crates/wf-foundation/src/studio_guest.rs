//! Studio guests: visitors of the public tools (`/api/studio/v1`, served
//! through `wf_developer::studio_gateway`) and of OCR (`/api/ocr/v1`, wf-ocr)
//! who are not signed in (the workspace plan's ADDENDUM 2026-11-03).
//!
//! - Identity: the `wf_studio_guest` cookie (httpOnly, Secure,
//!   SameSite=Lax, path `/api/`, 30 days) holds an opaque signed token naming
//!   a random guest id (`sg_` + 26 base32 characters). The token is
//!   HMAC-SHA256 under a key derived from the core's session secret
//!   ([`SessionCredentials::derived_key`]), verified in constant time.
//! - Network cap: [`Keys::network_key`] is HMAC-SHA256 (another derived key)
//!   of the trusted client address (`TransportFacts::client_ip`, which the
//!   edge reads from Nginx's `X-Real-IP`, never a caller's
//!   `X-Forwarded-For`), the whole address for IPv4 and the /64 prefix for
//!   IPv6, stored as hex. The raw address is never stored.
//! - Human check: a guest's run needs a pass of the same verifier sign-up
//!   uses ([`crate::human_check`], action [`HUMAN_CHECK_ACTION`]); a pass is
//!   remembered on the guest's `StudioGuest` row for an hour.
//! - Ownership: guest runs and jobs belong to one internal guest owner
//!   ([`GUEST_OWNER_USER_ID`], its organisation and workspace, created by
//!   migration `20261103100100_studio_guests`) and carry the guest id; reads
//!   are scoped to it.
//!
//! The only data kept about a guest is the random id, the network key and
//! the time of the last human check.

use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;
use sqlx::PgPool;

use crate::Ctx;
use crate::human_check::{self, Decision, Mode};
use crate::session::SessionCredentials;

pub const COOKIE_NAME: &str = "wf_studio_guest";
pub const COOKIE_MAX_AGE_SECONDS: i64 = 30 * 24 * 60 * 60;
/// The internal owner of every guest run and job (migration
/// `20261103100100_studio_guests`); it has no password, no sign-in account
/// and an undeliverable address.
pub const GUEST_OWNER_USER_ID: &str = "wf_studio_guest_owner";
pub const GUEST_ORGANISATION_ID: &str = "wf_studio_guest_org";
pub const GUEST_WORKSPACE_ID: &str = "wf_studio_guest_workspace";
/// Free runs per guest, and per network, per channel and UTC month.
pub const FREE_RUNS_PER_MONTH: i64 = 100;
/// A guest run is free only up to this many pages; a guest has no other way
/// to pay, so a longer run asks the guest to sign up.
pub const FREE_PAGE_LIMIT: i64 = 15;
/// QF-5913: the guest upload limit is the FREE plan's (100 MB), from the one
/// plan table (`shared/limits/tool-limits.json`); the Studio catalogue's
/// `freeUploadBytes` is generated from the same entry.
pub fn max_upload_bytes() -> i64 {
    crate::upload_limits::plan_max_file_bytes("FREE")
}
/// Guest results are kept this long (QF-5950: the one tool file keep time,
/// `shared/limits/tool-limits.json` retention.toolFileSeconds).
pub const RESULT_RETENTION_HOURS: i64 = crate::tool_retention::TOOL_FILE_HOURS;
/// The Turnstile action of a guest run's human check (the public pages
/// solve the widget with it; `src/lib/human-check-contract.ts`).
pub const HUMAN_CHECK_ACTION: &str = "studio_run";
/// A passed human check is remembered this long.
pub const HUMAN_CHECK_FRESH_SECONDS: i64 = 60 * 60;
pub const SIGN_UP_URL: &str = "/sign-up";

const ID_PREFIX: &str = "sg_";
const ID_LENGTH: usize = 26;
const BASE32: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
const TOKEN_VERSION: &str = "v1";

/// A new random guest id: `sg_` and 26 base32 characters (130 bits) from
/// the OS generator.
pub fn new_guest_id() -> String {
    let mut rng = rand::rngs::OsRng;
    let id: String = (0..ID_LENGTH)
        .map(|_| BASE32[rng.gen_range(0..BASE32.len())] as char)
        .collect();
    format!("{ID_PREFIX}{id}")
}

pub fn valid_guest_id(value: &str) -> bool {
    value.strip_prefix(ID_PREFIX).is_some_and(|rest| {
        rest.len() == ID_LENGTH && rest.bytes().all(|byte| BASE32.contains(&byte))
    })
}

/// A network key: 64 lowercase hex characters.
pub fn valid_network_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The keys the cookie and the network key are made with.
#[derive(Clone)]
pub struct Keys {
    cookie: [u8; 32],
    network: [u8; 32],
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("studio_guest::Keys(..)")
    }
}

fn mac(key: &[u8], message: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(message.as_bytes());
    mac
}

impl Keys {
    pub fn new(credentials: &SessionCredentials) -> Self {
        Self {
            cookie: credentials.derived_key("studio-guest-cookie"),
            network: credentials.derived_key("studio-guest-network"),
        }
    }

    pub fn from_ctx(ctx: &Ctx) -> Self {
        Self::new(&ctx.state.config.credentials)
    }

    /// The cookie value naming `guest_id`: `v1.<guest id>.<base64url mac>`.
    pub fn issue(&self, guest_id: &str) -> String {
        let signed = format!("{TOKEN_VERSION}.{guest_id}");
        let signature = URL_SAFE_NO_PAD.encode(mac(&self.cookie, &signed).finalize().into_bytes());
        format!("{signed}.{signature}")
    }

    /// The guest id a cookie value names, when its signature is ours.
    pub fn verify(&self, token: &str) -> Option<String> {
        let mut parts = token.split('.');
        let (Some(TOKEN_VERSION), Some(guest_id), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        if !valid_guest_id(guest_id) || signature.len() != 43 {
            return None;
        }
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        mac(&self.cookie, &format!("{TOKEN_VERSION}.{guest_id}"))
            .verify_slice(&signature)
            .ok()?;
        Some(guest_id.to_owned())
    }

    /// The network key of a client address: HMAC-SHA256 hex of the IPv4
    /// address, or of the /64 prefix of an IPv6 address (an IPv4-mapped
    /// IPv6 address counts as its IPv4 address). `None` for anything that
    /// is not one address.
    pub fn network_key(&self, client_ip: &str) -> Option<String> {
        let address: std::net::IpAddr = client_ip.trim().parse().ok()?;
        let network = match address {
            std::net::IpAddr::V4(v4) => format!("v4:{v4}"),
            std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => format!("v4:{v4}"),
                None => {
                    let s = v6.segments();
                    format!(
                        "v6:{:04x}:{:04x}:{:04x}:{:04x}::/64",
                        s[0], s[1], s[2], s[3]
                    )
                }
            },
        };
        Some(hex::encode(
            mac(&self.network, &network).finalize().into_bytes(),
        ))
    }
}

/// Every `wf_studio_guest` value the request's cookies carry.
pub fn cookie_values(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .filter(|(name, _)| *name == COOKIE_NAME)
        .map(|(_, value)| value.trim().trim_matches('"').to_owned())
        .collect()
}

/// The `Set-Cookie` value that stores `token`.
pub fn set_cookie(token: &str) -> String {
    format!(
        "{COOKIE_NAME}={token}; Path=/api/; Max-Age={COOKIE_MAX_AGE_SECONDS}; HttpOnly; Secure; SameSite=Lax"
    )
}

/// One guest request: the guest, its network key, and the cookie to set
/// when the guest is new (or its cookie was not ours).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guest {
    pub id: String,
    pub network_key: String,
    pub set_cookie: Option<String>,
}

impl Guest {
    /// The signed internal actor that carries a guest to the platform server
    /// (`guest:<id>:<network key>`).
    pub fn actor(&self) -> String {
        format!("guest:{}:{}", self.id, self.network_key)
    }
}

/// The guest and network key an actor names ([`Guest::actor`]).
pub fn parse_actor(actor: &str) -> Option<(String, String)> {
    let (id, network_key) = actor.strip_prefix("guest:")?.split_once(':')?;
    (valid_guest_id(id) && valid_network_key(network_key))
        .then(|| (id.to_owned(), network_key.to_owned()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestRefusal {
    /// The edge gave no trusted client address, so the network cap cannot
    /// be applied: guests are not served.
    NoClientAddress,
}

/// The guest of a request with no session: the one its cookie names, or a
/// new one (with the cookie to set).
pub fn resolve(ctx: &Ctx) -> Result<Guest, GuestRefusal> {
    let keys = Keys::from_ctx(ctx);
    let network_key = ctx
        .facts
        .client_ip
        .as_deref()
        .and_then(|ip| keys.network_key(ip))
        .ok_or(GuestRefusal::NoClientAddress)?;
    let known = cookie_values(&ctx.headers)
        .iter()
        .find_map(|token| keys.verify(token));
    Ok(match known {
        Some(id) => Guest {
            id,
            network_key,
            set_cookie: None,
        },
        None => {
            let id = new_guest_id();
            let cookie = set_cookie(&keys.issue(&id));
            Guest {
                id,
                network_key,
                set_cookie: Some(cookie),
            }
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HumanCheck {
    Passed,
    /// No valid token: 403 `human_check_required`.
    Required,
    /// The verifier could not be reached: 503.
    Unavailable,
}

/// Whether the guest passed a human check in the last hour.
pub async fn human_check_fresh(pool: &PgPool, guest_id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "StudioGuest" WHERE id = $1
             AND "humanCheckedAt" > NOW() - make_interval(secs => $2))"#,
    )
    .bind(guest_id)
    .bind(HUMAN_CHECK_FRESH_SECONDS as f64)
    .fetch_one(pool)
    .await
}

/// Remembers a passed human check on the guest's row.
pub async fn remember_human_check(pool: &PgPool, guest_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO "StudioGuest" (id, "humanCheckedAt", "createdAt", "updatedAt") VALUES ($1, NOW(), NOW(), NOW())
           ON CONFLICT (id) DO UPDATE SET "humanCheckedAt" = NOW(), "updatedAt" = NOW()"#,
    )
    .bind(guest_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// The human check of a guest's run: a pass remembered in the last hour, or
/// a valid `X-Wellfriend-Human-Check` token now (then remembered). While the
/// check is on, a request without an `Origin` (which the sign-up check lets
/// through) is refused: browsers send one on every POST.
pub async fn human_check(ctx: &Ctx, guest_id: &str) -> Result<HumanCheck, sqlx::Error> {
    if human_check_fresh(&ctx.state.pool, guest_id).await? {
        return Ok(HumanCheck::Passed);
    }
    let origin = ctx
        .headers
        .get("origin")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| !value.is_empty());
    if !origin && human_check::config().mode != Mode::Off {
        return Ok(HumanCheck::Required);
    }
    Ok(match human_check::evaluate(ctx, HUMAN_CHECK_ACTION).await {
        Decision::Passed => {
            remember_human_check(&ctx.state.pool, guest_id).await?;
            HumanCheck::Passed
        }
        Decision::Skipped | Decision::Monitored => HumanCheck::Passed,
        Decision::Failed(_) => HumanCheck::Required,
        Decision::Unavailable(_) => HumanCheck::Unavailable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Keys {
        Keys::new(&SessionCredentials::new(true, &[7_u8; 32]).unwrap())
    }

    #[test]
    fn guest_ids_are_random_base32() {
        let id = new_guest_id();
        assert!(valid_guest_id(&id), "{id}");
        assert_eq!(id.len(), 3 + 26);
        assert_ne!(new_guest_id(), id);
        for bad in [
            "",
            "sg_",
            "sg_ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            "xx_abcdefghijklmnopqrstuvwxyz",
            "sg_abcdefghijklmnopqrstuvwxy1",
        ] {
            assert!(!valid_guest_id(bad), "{bad}");
        }
    }

    #[test]
    fn tokens_verify_only_with_our_key_and_unchanged() {
        let keys = keys();
        let id = new_guest_id();
        let token = keys.issue(&id);
        assert_eq!(keys.verify(&token).as_deref(), Some(id.as_str()));
        let other = Keys::new(&SessionCredentials::new(true, &[8_u8; 32]).unwrap());
        assert_eq!(other.verify(&token), None, "another secret");
        let forged = token.replacen(&id, &new_guest_id(), 1);
        assert_eq!(
            keys.verify(&forged),
            None,
            "another id under the same signature"
        );
        assert_eq!(keys.verify(&format!("{token}.x")), None);
        assert_eq!(keys.verify(&token.replacen("v1.", "v2.", 1)), None);
        assert_eq!(keys.verify(""), None);
        // The cookie and network keys differ from each other.
        assert_ne!(keys.cookie, keys.network);
    }

    #[test]
    fn network_keys_cover_an_ipv6_slash_64_and_a_whole_ipv4_address() {
        let keys = keys();
        let v4 = keys.network_key("203.0.113.7").unwrap();
        assert!(valid_network_key(&v4));
        assert_ne!(keys.network_key("203.0.113.8").unwrap(), v4);
        assert_eq!(keys.network_key("::ffff:203.0.113.7").unwrap(), v4);
        let v6 = keys.network_key("2001:db8:1:2:aaaa::1").unwrap();
        assert_eq!(keys.network_key("2001:db8:1:2:ffff:1:2:3").unwrap(), v6);
        assert_ne!(keys.network_key("2001:db8:1:3::1").unwrap(), v6);
        assert!(!v4.contains("203"));
        assert_eq!(keys.network_key("203.0.113.7, 10.0.0.1"), None);
        assert_eq!(keys.network_key("not-an-ip"), None);
    }

    #[test]
    fn the_cookie_is_http_only_secure_lax_on_the_api_path() {
        let cookie = set_cookie("v1.x.y");
        assert_eq!(
            cookie,
            "wf_studio_guest=v1.x.y; Path=/api/; Max-Age=2592000; HttpOnly; Secure; SameSite=Lax"
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            "a=1; wf_studio_guest=v1.abc.def; b=2".parse().unwrap(),
        );
        assert_eq!(cookie_values(&headers), ["v1.abc.def"]);
    }

    #[test]
    fn guest_runs_are_checked_with_the_studio_run_action() {
        assert_eq!(HUMAN_CHECK_ACTION, "studio_run");
    }

    #[test]
    fn actors_round_trip() {
        let guest = Guest {
            id: new_guest_id(),
            network_key: keys().network_key("198.51.100.1").unwrap(),
            set_cookie: None,
        };
        assert_eq!(
            parse_actor(&guest.actor()),
            Some((guest.id.clone(), guest.network_key.clone()))
        );
        assert!(guest.actor().len() <= 200);
        assert_eq!(parse_actor("key:abc"), None);
        assert_eq!(parse_actor(&format!("guest:{}:zz", guest.id)), None);
    }
}
