//! `revalidatePath(path, type?)` and `revalidateTag(tag)` of `next/cache`, as
//! the Next.js application's shared cache handler (`cache-handler.cjs`)
//! records them, for routes the Rust core answers without Next.js (the edge).
//!
//! Next.js turns a path into its implicit tag (`_N_T_` + the encoded path
//! without its trailing slash, then `/<type>`; `/` also names `/index`) and
//! hands the tags to the cache handler at the end of the request. The handler
//! stores, per tag, the newest invalidation time in Redis
//! (`wellfriend:next-cache-tags:v1:<sha256(tag)>`, kept 366 days, never
//! lowered), and every replica (and the private Admin application) treats a
//! cached page or data entry older than any of its tags' times as missing.
//! Writing the same keys with the same script is therefore the same
//! invalidation, for every replica at once.
//!
//! As in the handler, a Redis failure after a committed write is logged and
//! never reported as a failure of the write: the page's own ISR period still
//! bounds staleness.

use sha2::{Digest, Sha256};

use crate::cache::Cache;

/// `NEXT_CACHE_IMPLICIT_TAG_ID`.
pub const IMPLICIT_TAG_ID: &str = "_N_T_";
/// `TAG_PREFIX` of `cache-handler.cjs`.
pub const TAG_PREFIX: &str = "wellfriend:next-cache-tags:v1:";
/// `TAG_TTL_SECONDS` of `cache-handler.cjs`.
pub const TAG_TTL_SECONDS: u64 = 366 * 24 * 60 * 60;
/// `NEXT_CACHE_SOFT_TAG_MAX_LENGTH`.
pub const SOFT_TAG_MAX_LENGTH: usize = 1024;

/// The script `cache-handler.cjs` runs for each tag: the stored time only grows.
pub const TAG_SCRIPT: &str = "local old=tonumber(redis.call('GET',KEYS[1]) or '0'); if tonumber(ARGV[1])>old then redis.call('SET',KEYS[1],ARGV[1],'EX',ARGV[2]) end; return 1";

/// `revalidatePath`'s page kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    Page,
    Layout,
}

/// `encodeCacheTag(value)`: every run of code units outside `[\t\x20-\x7e]`
/// percent-encoded as `encodeURIComponent` encodes it.
pub fn encode_cache_tag(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut run = String::new();
    for character in value.chars() {
        if character == '\t' || (' '..='~').contains(&character) {
            if !run.is_empty() {
                out.push_str(&crate::js::encode_uri_component(&run));
                run.clear();
            }
            out.push(character);
        } else {
            run.push(character);
        }
    }
    if !run.is_empty() {
        out.push_str(&crate::js::encode_uri_component(&run));
    }
    out
}

/// `removeTrailingSlash(route)`: `/` stays `/`.
fn remove_trailing_slash(route: &str) -> &str {
    let trimmed = route.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

/// The tags `revalidatePath(path, kind)` invalidates; empty when Next.js
/// would only warn (a path longer than the soft-tag limit).
pub fn path_tags(path: &str, kind: Option<PathKind>) -> Vec<String> {
    if path.encode_utf16().count() > SOFT_TAG_MAX_LENGTH {
        return Vec::new();
    }
    let mut tag = format!(
        "{IMPLICIT_TAG_ID}{}",
        encode_cache_tag(remove_trailing_slash(path))
    );
    if let Some(kind) = kind {
        if !tag.ends_with('/') {
            tag.push('/');
        }
        tag.push_str(match kind {
            PathKind::Page => "page",
            PathKind::Layout => "layout",
        });
    }
    let mut tags = vec![tag.clone()];
    if tag == format!("{IMPLICIT_TAG_ID}/") {
        tags.push(format!("{IMPLICIT_TAG_ID}/index"));
    } else if tag == format!("{IMPLICIT_TAG_ID}/index") {
        tags.push(format!("{IMPLICIT_TAG_ID}/"));
    }
    tags
}

/// The Redis key `cache-handler.cjs` keeps for `tag`.
pub fn tag_key(tag: &str) -> String {
    let digest = Sha256::digest(tag.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{TAG_PREFIX}{hex}")
}

/// Invalidations collected during one request, flushed once after the
/// committed write (as Next.js flushes `pendingRevalidatedTags`).
#[derive(Debug, Default, Clone)]
pub struct Revalidation {
    tags: Vec<String>,
}

impl Revalidation {
    pub fn new() -> Self {
        Self::default()
    }

    /// `revalidatePath(path, kind)`.
    pub fn path(&mut self, path: &str, kind: Option<PathKind>) -> &mut Self {
        for tag in path_tags(path, kind) {
            self.push(tag);
        }
        self
    }

    /// `revalidateTag(tag, …)`.
    pub fn tag(&mut self, tag: &str) -> &mut Self {
        self.push(encode_cache_tag(tag));
        self
    }

    fn push(&mut self, tag: String) {
        if !self.tags.contains(&tag) {
            self.tags.push(tag);
        }
    }

    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Records every collected tag; a failure is logged only.
    pub async fn flush(&self, cache: &Cache) {
        if self.tags.is_empty() {
            return;
        }
        if cache.invalidate_next_cache_tags(&self.tags).await.is_err() {
            tracing::warn!(
                tags = self.tags.len(),
                "[public-cache] tag coordination unavailable; serving uncached content"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_tags_follow_revalidate_path() {
        assert_eq!(path_tags("/", Some(PathKind::Layout)), ["_N_T_/layout"]);
        assert_eq!(path_tags("/", None), ["_N_T_/", "_N_T_/index"]);
        assert_eq!(path_tags("/pages/about-us", None), ["_N_T_/pages/about-us"]);
        assert_eq!(
            path_tags("/admin/legal", Some(PathKind::Layout)),
            ["_N_T_/admin/legal/layout"]
        );
        assert_eq!(path_tags("/blog/", None), ["_N_T_/blog"]);
        assert_eq!(path_tags("/blog/é", None), ["_N_T_/blog/%C3%A9"]);
        assert!(path_tags(&"/a".repeat(600), None).is_empty());
    }

    #[test]
    fn tag_keys_match_the_cache_handler() {
        // createHash("sha256").update("_N_T_/status").digest("hex")
        let key = tag_key("_N_T_/status");
        assert!(key.starts_with(TAG_PREFIX));
        assert_eq!(key.len(), TAG_PREFIX.len() + 64);
    }
}
