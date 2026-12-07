//! Profile picture files (`src/lib/avatar-storage.ts`): where they live and
//! which names are ours. Shared by the upload route (`wf_auth::avatar_upload`)
//! and account erasure, which removes the file with the account (QF-2764).
//! r54: the 32/64/128 px variants beside each picture and the versioned
//! `/api/pictures/{publicUserId}` URL other people's pages use (QF-4180).

use std::path::{Path, PathBuf};

/// `avatarStorageRoot()`.
pub fn storage_root() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    match std::env::var("WELLFRIEND_AVATAR_STORAGE_ROOT")
        .ok()
        .map(|root| crate::js::trim(&root).to_owned())
        .filter(|root| !root.is_empty())
    {
        Some(configured) => cwd.join(configured),
        None => cwd.join("var").join("avatars"),
    }
}

/// `validAvatarFilename(value)`: `/^avatar-[a-f0-9-]{20,64}\.webp$/i`.
pub fn valid_filename(value: &str) -> bool {
    let lower = value.to_lowercase();
    lower
        .strip_prefix("avatar-")
        .and_then(|rest| rest.strip_suffix(".webp"))
        .is_some_and(|middle| {
            (20..=64).contains(&middle.len())
                && middle.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        })
}

/// `filenameFromAvatarUrl(value)`.
pub fn filename_from_url(value: Option<&str>) -> Option<String> {
    let value = value.filter(|value| !value.is_empty())?;
    let pathname = value.split('?').next().unwrap_or("");
    let rest = pathname
        .strip_prefix("/api/avatars/")
        .or_else(|| pathname.strip_prefix("/avatars/"))?;
    valid_filename(rest).then(|| rest.to_owned())
}

/// `containedAvatarPath(root, filename)`.
pub fn contained(root: &Path, filename: &str) -> Option<PathBuf> {
    valid_filename(filename).then(|| root.join(filename))
}

// ---- Profile pictures of other people (r54, QF-4180..QF-4183) -------------------------

/// The square sizes kept beside each stored picture (`?s=` of
/// `/api/pictures/{publicUserId}`); the stored original is 512 px.
pub const VARIANT_SIZES: [u32; 3] = [32, 64, 128];
/// The side of the stored original.
pub const ORIGINAL_SIZE: u32 = 512;

/// The variant a requested size is served from: the smallest kept size at
/// least as large, or `None` (the original) above 128 or when nothing was asked.
pub fn variant_for(requested: Option<u32>) -> Option<u32> {
    let requested = requested?;
    VARIANT_SIZES.into_iter().find(|size| *size >= requested)
}

/// Where the `size` variant of `filename` lives: `<root>/sizes/<stem>-<size>.webp`.
/// `/api/avatars/{filename}` reads `<root>/<filename>` only ([`contained`]),
/// so a variant is never reachable through it.
pub fn variant_path(root: &Path, filename: &str, size: u32) -> Option<PathBuf> {
    if !valid_filename(filename) || !VARIANT_SIZES.contains(&size) {
        return None;
    }
    let stem = &filename[..filename.len() - ".webp".len()];
    Some(root.join("sizes").join(format!("{stem}-{size}.webp")))
}

/// Every file of a stored picture: the original and its variants.
pub fn all_paths(root: &Path, filename: &str) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = contained(root, filename).into_iter().collect();
    paths.extend(
        VARIANT_SIZES
            .into_iter()
            .filter_map(|size| variant_path(root, filename, size)),
    );
    paths
}

/// The bytes of a stored picture (QF-4195): the `size` variant when it exists,
/// else the original, `None` when neither does. Reads go through `tokio::fs`,
/// so file I/O runs on the blocking pool and never stalls an async worker;
/// each read is bounded by [`PICTURE_READ_TIMEOUT`].
pub async fn read_picture(root: &Path, filename: &str, size: Option<u32>) -> std::io::Result<Option<(Vec<u8>, Option<u32>)>> {
    async fn read(path: PathBuf) -> std::io::Result<Option<Vec<u8>>> {
        match tokio::time::timeout(PICTURE_READ_TIMEOUT, tokio::fs::read(&path)).await {
            Ok(Ok(bytes)) => Ok(Some(bytes)),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "picture read timed out")),
        }
    }
    if let Some(size) = variant_for(size)
        && let Some(path) = variant_path(root, filename, size)
        && let Some(bytes) = read(path).await?
    {
        return Ok(Some((bytes, Some(size))));
    }
    let Some(path) = contained(root, filename) else {
        return Ok(None);
    };
    Ok(read(path).await?.map(|bytes| (bytes, None)))
}

/// The longest a stored picture read may take before the request answers.
pub const PICTURE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Removes a stored picture and its variants; a missing file is not an error.
pub async fn remove_all(root: &Path, filename: &str) -> std::io::Result<u64> {
    let mut removed = 0;
    for path in all_paths(root, filename) {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(removed)
}

/// The version of a stored picture in its public URL: the first 12 hex
/// digits of the SHA-256 of its file name. A new upload has a new name, so
/// its URL changes and every cached copy is replaced; the hash never reveals
/// the file name itself (which `/api/avatars/{filename}` serves to its owner).
pub fn version(filename: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(filename.as_bytes()))[..12].to_owned()
}

/// The stored picture file of a user (`avatarUrl` first, then `image`), when
/// it is one of ours. Provider images (an OAuth `https://` picture) are not
/// served for other people.
pub fn stored_filename(avatar_url: Option<&str>, image: Option<&str>) -> Option<String> {
    filename_from_url(avatar_url).or_else(|| filename_from_url(image))
}

/// The URL other people's pages use for a user's picture,
/// `/api/pictures/{publicUserId}?v=<version>`, or `None` without a stored
/// picture (the page draws initials). Access is decided by the route.
pub fn picture_path(
    public_user_id: Option<&str>,
    avatar_url: Option<&str>,
    image: Option<&str>,
) -> Option<String> {
    let public_user_id = public_user_id.filter(|id| !id.is_empty())?;
    let filename = stored_filename(avatar_url, image)?;
    Some(format!(
        "/api/pictures/{public_user_id}?v={}",
        version(&filename)
    ))
}

/// QF-4432: the picture a member shows in one organisation. Their own
/// organisation picture (`Membership."pictureUrl"`, one of our stored files)
/// when they chose one, as
/// `/api/pictures/{publicUserId}?org={organisationPublicId}&v=<version>`;
/// otherwise their profile picture ([`picture_path`]), which is the default.
pub fn org_picture_path(
    public_user_id: Option<&str>,
    member_picture: Option<&str>,
    avatar_url: Option<&str>,
    image: Option<&str>,
    organisation_public_id: &str,
) -> Option<String> {
    let public_user_id = public_user_id.filter(|id| !id.is_empty())?;
    let organisation_ok = !organisation_public_id.is_empty()
        && organisation_public_id.len() <= 64
        && organisation_public_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if organisation_ok && let Some(filename) = filename_from_url(member_picture) {
        return Some(format!(
            "/api/pictures/{public_user_id}?org={organisation_public_id}&v={}",
            version(&filename)
        ));
    }
    picture_path(Some(public_user_id), avatar_url, image)
}

/// A SQL expression for the picture fields of the user `user_id_expr` names
/// (a column of the outer query), as one JSON object, `NULL` without such a
/// user or while the account is being erased. Read it back with
/// [`picture_from_json`]; queries over tables without a `User` join (support
/// messages) use it instead of a join that would make their columns
/// ambiguous (QF-4184).
pub fn picture_subquery(user_id_expr: &str) -> String {
    format!(
        r#"(SELECT json_build_object('publicUserId', pu."publicUserId", 'avatarUrl', pu."avatarUrl", 'image', pu.image)
            FROM "User" pu WHERE pu.id = {user_id_expr} AND pu."deletionRequestedAt" IS NULL AND pu."accountKind" = 'person')"#
    )
}

/// [`picture_path`] from a [`picture_subquery`] value.
pub fn picture_from_json(value: Option<&serde_json::Value>) -> Option<String> {
    let value = value?;
    let field = |key: &str| value.get(key).and_then(serde_json::Value::as_str);
    picture_path(field("publicUserId"), field("avatarUrl"), field("image"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn organisation_pictures_default_to_the_profile_picture() {
        let own = format!("/api/avatars/{NAME}");
        let profile = picture_path(Some("usr_9"), Some(&own), None).unwrap();
        assert_eq!(org_picture_path(Some("usr_9"), None, Some(&own), None, "org_1").unwrap(), profile);
        let chosen = org_picture_path(Some("usr_9"), Some(&own), None, None, "org_1").unwrap();
        assert!(chosen.starts_with("/api/pictures/usr_9?org=org_1&v="), "{chosen}");
        // Not one of our files, or a malformed organisation id: the profile picture (here none).
        assert_eq!(org_picture_path(Some("usr_9"), Some("https://x.test/a.png"), None, None, "org_1"), None);
        assert_eq!(org_picture_path(Some("usr_9"), Some(&own), None, None, "org 1&x"), None);
        assert_eq!(org_picture_path(None, Some(&own), None, None, "org_1"), None);
    }

    #[test]
    fn subquery_values_read_back() {
        let value = serde_json::json!({ "publicUserId": "usr_9", "avatarUrl": format!("/api/avatars/{NAME}"), "image": null });
        assert!(picture_from_json(Some(&value)).unwrap().starts_with("/api/pictures/usr_9?v="));
        assert_eq!(picture_from_json(None), None);
        assert_eq!(picture_from_json(Some(&serde_json::json!({ "publicUserId": "usr_9" }))), None);
        assert!(picture_subquery(r#""senderUserId""#).contains(r#"pu."deletionRequestedAt" IS NULL"#));
    }

    const NAME: &str = "avatar-0123456789abcdef0123456789.webp";

    #[test]
    fn variants_and_paths() {
        assert_eq!(variant_for(Some(20)), Some(32));
        assert_eq!(variant_for(Some(64)), Some(64));
        assert_eq!(variant_for(Some(100)), Some(128));
        assert_eq!(variant_for(Some(400)), None);
        assert_eq!(variant_for(None), None);
        let root = Path::new("/r");
        assert_eq!(
            variant_path(root, NAME, 64).unwrap(),
            Path::new("/r/sizes/avatar-0123456789abcdef0123456789-64.webp")
        );
        assert!(variant_path(root, NAME, 65).is_none());
        assert!(variant_path(root, "../etc/passwd", 64).is_none());
        assert_eq!(all_paths(root, NAME).len(), 4);
        // A variant lives under `sizes/`, never beside the originals that
        // `/api/avatars/{filename}` reads (`contained` joins the root only).
        let variant_name = "avatar-0123456789abcdef0123456789-64.webp";
        assert_ne!(
            contained(root, variant_name).unwrap(),
            variant_path(root, NAME, 64).unwrap()
        );
    }

    #[test]
    fn picture_urls_carry_a_version_not_the_file_name() {
        let url = picture_path(Some("usr_1"), Some(&format!("/api/avatars/{NAME}")), None).unwrap();
        assert!(url.starts_with("/api/pictures/usr_1?v="));
        assert!(!url.contains("0123456789abcdef"));
        assert_eq!(url.len(), "/api/pictures/usr_1?v=".len() + 12);
        assert_ne!(version(NAME), version("avatar-1123456789abcdef0123456789.webp"));
        assert_eq!(picture_path(Some("usr_1"), None, Some("https://lh3.example/a.jpg")), None);
        assert_eq!(picture_path(None, Some(&format!("/api/avatars/{NAME}")), None), None);
        assert_eq!(
            stored_filename(None, Some(&format!("/api/avatars/{NAME}"))),
            Some(NAME.to_owned())
        );
    }
}
