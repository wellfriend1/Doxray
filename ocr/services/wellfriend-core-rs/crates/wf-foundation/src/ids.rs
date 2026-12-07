//! Identifier sources shared with the TypeScript writers.
//!
//! * `public_id` is `createPlatformPublicId` (`src/platform/ids.ts`): a known
//!   prefix, `_`, and 18 random bytes as unpadded base64url.
//! * `row_id` is Prisma's `@default(cuid())`, produced by the same cuid v1
//!   generator family the installed Prisma engine uses.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;

pub const PLATFORM_PUBLIC_ID_PREFIXES: &[&str] = &[
    "org", "ws", "doc", "ver", "obj", "prov", "repr", "aud", "evt", "evi", "svc", "link", "lpol",
    "lrcp", "lch", "lat", "rcp", "vsess", "vse", "vder", "veng", "vpage", "sreg", "eorg", "emb",
    "lrev", "ann", "anth", "anrp", "anas", "anmg", "anex", "form", "fld", "fsub", "fatt", "fval",
    "fexp", "wfl", "wfv", "wrun", "wstep", "wappr", "wsch", "wuse", "vrel", "whend", "whevr",
    "whkey", "whdel", "what", "room", "rfld", "rdoc", "rpart", "rgrp", "rper", "rprv", "rrev",
    "rarch", "stake", "aplan", "atask", "dreq", "drc", "drev", "drtpl", "drtv", "rque", "rans",
    "rqat", "rqref", "port", "pann", "pres", "irun", "pevd", "evsp", "etbl", "dcls", "exsc",
    "exsv", "exrs", "exfd", "rvwi", "rvwd", "ifnd", "reqp", "reqv", "req", "cres", "qcon", "qque",
    "qans", "qcit", "redc", "redr", "atpl", "atpv", "tgls", "tglv", "case", "cent", "cevt",
    "fdraft", "ftx", "fupd", "fcom", "fsug", "fown", "fprs", "dtpl", "dtv", "eds", "pedit",
    "pedtx", "sigreq", "sigrec", "sigfld", "sigevt", "sigcred", "sigval", "sigvr", "conacct",
    "conop", "conevt", "mcpcli", "mcpgr", "agent", "arun", "atcall", "aappr", "docai", "oinv",
    // Slice 4 (QF-2260, QF-2267): chat channels, direct threads, messages and
    // organisation support records.
    "chn", "dmt", "msg", "sorg",
    // Slice 3: custom plans, their assignments, quotes and Team plans.
    "cplan", "cpa", "quo", "tplan",
    // QF-3421: a Secure link's own watermark profile.
    "wmark",
    // QF-8352, QF-8356: a workspace's secure link block entry and saved preset.
    "lblk", "lpre",
    // QF-9240: an organisation close or a move of content into one (or back).
    "otr",
    // The private Admin MCP grants (owner-approved agent access).
    "amcp",
];

/// `randomBytes(bytes).toString("base64url")`.
pub fn random_base64url(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}

/// `createPlatformPublicId(prefix)`. Panics on an unknown prefix, exactly as a
/// TypeScript caller could not compile one.
pub fn public_id(prefix: &str) -> String {
    assert!(
        PLATFORM_PUBLIC_ID_PREFIXES.contains(&prefix),
        "unknown platform public id prefix {prefix}"
    );
    format!("{prefix}_{}", random_base64url(18))
}

/// `pdec_…` policy decision identifiers.
pub fn decision_id() -> String {
    format!("pdec_{}", random_base64url(18))
}

/// `wf_usr_` + 24 random bytes as base64url (32 characters).
pub fn public_user_id() -> String {
    format!("wf_usr_{}", random_base64url(24))
}

pub fn is_valid_public_user_id(value: &str) -> bool {
    value.strip_prefix("wf_usr_").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

/// A Prisma `cuid()` row identifier.
pub fn row_id() -> String {
    cuid::cuid1().expect("cuid source must be available")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_ids_have_the_typescript_shape() {
        let id = public_id("doc");
        assert!(id.starts_with("doc_"));
        assert_eq!(id.len(), 4 + 24);
    }

    #[test]
    #[should_panic]
    fn unknown_prefix_is_refused() {
        public_id("nope");
    }

    #[test]
    fn public_user_ids_validate() {
        let id = public_user_id();
        assert!(is_valid_public_user_id(&id));
        assert!(!is_valid_public_user_id("wf_usr_short"));
    }

    #[test]
    fn row_ids_look_like_prisma_cuids() {
        let id = row_id();
        assert!(id.starts_with('c'));
        assert_eq!(id.len(), 25);
    }
}
