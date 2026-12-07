//! `readObjectStorageConfig` parity: every validation branch and message of
//! `src/backend/integrations/storage/config.ts`, plus adapter selection.

mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;

use wf_foundation::storage::Provider;
use wf_foundation::storage::config::{
    ConfigurationState, ObjectStorageConfig, ObjectStorageProvider, assert_vps_local_storage_root,
    create_object_storage, is_required_canonical_object_storage,
    object_storage_configuration_health, storage_from_config,
};

fn read(vars: &[(&str, &str)]) -> Result<ObjectStorageConfig, String> {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    ObjectStorageConfig::from_environment(|name| map.get(name).cloned()).map_err(|e| e.0)
}

fn err(vars: &[(&str, &str)]) -> String {
    read(vars).expect_err("configuration must be refused")
}

const BUNNY: &[(&str, &str)] = &[
    ("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "bunny_s3"),
    (
        "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
        "https://de-s3.storage.bunnycdn.com",
    ),
    ("WELLFRIEND_OBJECT_STORAGE_REGION", "de"),
    ("WELLFRIEND_OBJECT_STORAGE_BUCKET", "zone"),
    ("WELLFRIEND_OBJECT_STORAGE_ACCESS_KEY_ID", "zone"),
    (
        "WELLFRIEND_OBJECT_STORAGE_SECRET_ACCESS_KEY",
        "write-secret",
    ),
    (
        "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_SECRET_ACCESS_KEY",
        "read-secret",
    ),
    ("WELLFRIEND_OBJECT_STORAGE_CREDENTIAL_REVISION", "rev-1"),
];

const MINIO: &[(&str, &str)] = &[
    ("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "s3_compatible"),
    (
        "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
        "http://127.0.0.1:9000",
    ),
    ("WELLFRIEND_OBJECT_STORAGE_REGION", "us-east-1"),
    ("WELLFRIEND_OBJECT_STORAGE_BUCKET", "wellfriend"),
    ("WELLFRIEND_OBJECT_STORAGE_ACCESS_KEY_ID", "writer"),
    (
        "WELLFRIEND_OBJECT_STORAGE_SECRET_ACCESS_KEY",
        "write-secret",
    ),
    (
        "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_ACCESS_KEY_ID",
        "reader",
    ),
    (
        "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_SECRET_ACCESS_KEY",
        "read-secret",
    ),
    ("WELLFRIEND_OBJECT_STORAGE_CREDENTIAL_REVISION", "rev-1"),
];

fn with(
    base: &[(&'static str, &'static str)],
    overrides: &[(&'static str, &'static str)],
) -> Vec<(&'static str, &'static str)> {
    let mut vars: Vec<_> = base
        .iter()
        .filter(|(k, _)| !overrides.iter().any(|(o, _)| o == k))
        .copied()
        .collect();
    vars.extend(overrides.iter().filter(|(_, v)| *v != "<unset>").copied());
    vars
}

#[test]
fn defaults_are_local_and_disabled() {
    let config = read(&[]).unwrap();
    assert_eq!(config.provider, ObjectStorageProvider::Local);
    assert!(!config.required);
    assert_eq!(config.local_root, "./var/object-storage");
    assert_eq!(config.prefix, "wellfriend");
    assert_eq!(config.presign_ttl_seconds, 900);
    assert_eq!(config.endpoint, None);
    assert!(!is_required_canonical_object_storage(&config));
    assert!(storage_from_config(&config).unwrap().is_none());
    assert_eq!(
        create_object_storage(&config).unwrap_err().0,
        "The canonical object-storage adapter is not enabled; legacy local storage remains active."
    );
    // `trimmed(...) || "local"` and blank `REQUIRED` falls back to false.
    let config = read(&[
        ("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "  "),
        ("WELLFRIEND_OBJECT_STORAGE_REQUIRED", " "),
        ("WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS", ""),
        ("WELLFRIEND_OBJECT_STORAGE_PREFIX", ""),
    ])
    .unwrap();
    assert_eq!(config.provider, ObjectStorageProvider::Local);
    assert_eq!(config.prefix, "wellfriend");
    assert_eq!(config.presign_ttl_seconds, 900);
}

#[test]
fn provider_must_be_known() {
    assert_eq!(
        err(&[("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "minio")]),
        "WELLFRIEND_OBJECT_STORAGE_PROVIDER must be local, bunny_s3, s3_compatible, or vps_local."
    );
    // The provider is trimmed.
    assert_eq!(
        read(&[("WELLFRIEND_OBJECT_STORAGE_PROVIDER", " local\n")])
            .unwrap()
            .provider,
        ObjectStorageProvider::Local
    );
}

#[test]
fn required_flag_is_exactly_true_or_false() {
    for bad in ["TRUE", "1", "yes", " true"] {
        assert_eq!(
            err(&[("WELLFRIEND_OBJECT_STORAGE_REQUIRED", bad)]),
            "WELLFRIEND_OBJECT_STORAGE_REQUIRED must be true or false.",
            "{bad:?}"
        );
    }
    assert!(
        !read(&[("WELLFRIEND_OBJECT_STORAGE_REQUIRED", "false")])
            .unwrap()
            .required
    );
    assert_eq!(
        err(&[("WELLFRIEND_OBJECT_STORAGE_REQUIRED", "true")]),
        "WELLFRIEND_OBJECT_STORAGE_REQUIRED=true requires provider bunny_s3, s3_compatible, or vps_local."
    );
}

#[test]
fn presign_ttl_follows_parse_int() {
    let ttl =
        |value: &'static str| read(&[("WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS", value)]);
    assert_eq!(ttl("1").unwrap().presign_ttl_seconds, 1);
    assert_eq!(ttl("900").unwrap().presign_ttl_seconds, 900);
    assert_eq!(ttl(" 60s").unwrap().presign_ttl_seconds, 60);
    assert_eq!(ttl("1e3").unwrap().presign_ttl_seconds, 1);
    for bad in ["0", "901", "-5", "abc", "99999999999999999999999"] {
        assert_eq!(
            ttl(bad).unwrap_err(),
            "WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS must be between 1 and 900.",
            "{bad}"
        );
    }
}

#[test]
fn prefix_is_normalised_and_safe() {
    let prefix = |value: &'static str| read(&[("WELLFRIEND_OBJECT_STORAGE_PREFIX", value)]);
    assert_eq!(prefix(" //tenant/a/ ").unwrap().prefix, "tenant/a");
    assert_eq!(prefix("a//b").unwrap().prefix, "a//b");
    for bad in ["/", " /// ", "a\\b", "a/../b", "..", "  "] {
        assert_eq!(
            prefix(bad).unwrap_err(),
            "WELLFRIEND_OBJECT_STORAGE_PREFIX must be a safe relative key prefix.",
            "{bad:?}"
        );
    }
}

#[test]
fn bunny_configuration_is_complete_and_pinned() {
    let config = read(BUNNY).unwrap();
    assert_eq!(config.provider, ObjectStorageProvider::BunnyS3);
    assert_eq!(config.bucket.as_deref(), Some("zone"));
    assert!(!format!("{config:?}").contains("write-secret"));
    let storage = storage_from_config(&config).unwrap().unwrap();
    assert_eq!(storage.provider(), Provider::BunnyS3);
    assert!(storage.presigned_urls());

    let missing = err(&with(
        BUNNY,
        &[
            ("WELLFRIEND_OBJECT_STORAGE_REGION", "<unset>"),
            ("WELLFRIEND_OBJECT_STORAGE_CREDENTIAL_REVISION", " "),
        ],
    ));
    assert_eq!(
        missing,
        "Bunny object storage is missing: WELLFRIEND_OBJECT_STORAGE_REGION, WELLFRIEND_OBJECT_STORAGE_CREDENTIAL_REVISION."
    );
    assert_eq!(
        err(&[("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "bunny_s3")]),
        "Bunny object storage is missing: WELLFRIEND_OBJECT_STORAGE_ENDPOINT, WELLFRIEND_OBJECT_STORAGE_REGION, WELLFRIEND_OBJECT_STORAGE_BUCKET, WELLFRIEND_OBJECT_STORAGE_ACCESS_KEY_ID, WELLFRIEND_OBJECT_STORAGE_SECRET_ACCESS_KEY, WELLFRIEND_OBJECT_STORAGE_READ_ONLY_SECRET_ACCESS_KEY, WELLFRIEND_OBJECT_STORAGE_CREDENTIAL_REVISION."
    );
    assert_eq!(
        err(&with(
            BUNNY,
            &[("WELLFRIEND_OBJECT_STORAGE_ENDPOINT", "not a url")]
        )),
        "Invalid URL"
    );
    for unsafe_endpoint in [
        "http://de-s3.storage.bunnycdn.com",
        "http://10.0.0.1:9000",
        "ftp://localhost",
    ] {
        assert_eq!(
            err(&with(
                BUNNY,
                &[("WELLFRIEND_OBJECT_STORAGE_ENDPOINT", unsafe_endpoint)]
            )),
            "Object storage endpoint must use HTTPS (except loopback tests). ",
            "{unsafe_endpoint}"
        );
    }
    assert_eq!(
        err(&with(
            BUNNY,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
                "https://ny.storage.bunnycdn.com"
            )]
        )),
        "Bunny object storage must use the approved Frankfurt endpoint and de region."
    );
    assert_eq!(
        err(&with(BUNNY, &[("WELLFRIEND_OBJECT_STORAGE_REGION", "ny")])),
        "Bunny object storage must use the approved Frankfurt endpoint and de region."
    );
    // Loopback HTTP is exempt from the Frankfurt pin (tests).
    for loopback in [
        "http://127.0.0.1:9000",
        "http://localhost",
        "http://[::1]:9000",
    ] {
        read(&with(
            BUNNY,
            &[
                ("WELLFRIEND_OBJECT_STORAGE_ENDPOINT", loopback),
                ("WELLFRIEND_OBJECT_STORAGE_REGION", "x"),
            ],
        ))
        .unwrap_or_else(|e| panic!("{loopback}: {e}"));
    }
    assert_eq!(
        err(&with(
            BUNNY,
            &[("WELLFRIEND_OBJECT_STORAGE_ACCESS_KEY_ID", "other")]
        )),
        "Bunny S3 access key ID must equal the storage-zone/bucket name."
    );
    assert_eq!(
        err(&with(
            BUNNY,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_SECRET_ACCESS_KEY",
                "write-secret"
            )]
        )),
        "Bunny write and read-only credentials must be distinct."
    );
}

#[test]
fn s3_compatible_requires_a_distinct_read_only_identity() {
    let config = read(MINIO).unwrap();
    assert_eq!(config.provider, ObjectStorageProvider::S3Compatible);
    let storage = storage_from_config(&config).unwrap().unwrap();
    assert_eq!(storage.provider(), Provider::S3Compatible);
    assert_eq!(
        err(&with(
            MINIO,
            &[("WELLFRIEND_OBJECT_STORAGE_BUCKET", "<unset>")]
        )),
        "S3-compatible object storage is missing: WELLFRIEND_OBJECT_STORAGE_BUCKET."
    );
    assert_eq!(
        err(&with(
            MINIO,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_SECRET_ACCESS_KEY",
                "write-secret"
            )]
        )),
        "Bunny write and read-only credentials must be distinct."
    );
    assert_eq!(
        err(&with(
            MINIO,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_ACCESS_KEY_ID",
                "<unset>"
            )]
        )),
        "S3-compatible object storage is missing: WELLFRIEND_OBJECT_STORAGE_READ_ONLY_ACCESS_KEY_ID."
    );
    assert_eq!(
        err(&with(
            MINIO,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_READ_ONLY_ACCESS_KEY_ID",
                "writer"
            )]
        )),
        "S3-compatible write and read-only access key IDs must be distinct."
    );
    assert_eq!(
        err(&with(
            MINIO,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
                "http://minio.internal:9000"
            )]
        )),
        "Object storage endpoint must use HTTPS (except loopback tests). "
    );
    // No Frankfurt pin and no bucket==key rule for MinIO.
    read(&with(
        MINIO,
        &[(
            "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
            "https://minio.example",
        )],
    ))
    .unwrap();
}

#[test]
fn vps_local_root_checks() {
    let dir = common::private_dir();
    let root = dir.path().to_str().unwrap().to_owned();
    let vars = |root: &str| {
        vec![
            (
                "WELLFRIEND_OBJECT_STORAGE_PROVIDER".to_owned(),
                "vps_local".to_owned(),
            ),
            (
                "WELLFRIEND_OBJECT_STORAGE_REQUIRED".to_owned(),
                "true".to_owned(),
            ),
            (
                "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT".to_owned(),
                root.to_owned(),
            ),
        ]
    };
    let read_vps = |vars: Vec<(String, String)>| {
        let map: HashMap<String, String> = vars.into_iter().collect();
        ObjectStorageConfig::from_environment(|name| map.get(name).cloned()).map_err(|e| e.0)
    };

    let config = read_vps(vars(&format!("{root}/./")).clone()).unwrap();
    assert_eq!(config.local_root, root);
    assert_eq!(config.bucket.as_deref(), Some("vps-local"));
    assert_eq!(config.region.as_deref(), Some("vps-local"));
    let storage = storage_from_config(&config).unwrap().unwrap();
    assert_eq!(storage.provider(), Provider::VpsLocal);
    assert!(!storage.presigned_urls());

    let mut not_required = vars(&root);
    not_required.retain(|(k, _)| k != "WELLFRIEND_OBJECT_STORAGE_REQUIRED");
    assert_eq!(
        read_vps(not_required).unwrap_err(),
        "vps_local canonical storage requires WELLFRIEND_OBJECT_STORAGE_REQUIRED=true."
    );
    let mut default_root = vars(&root);
    default_root.retain(|(k, _)| k != "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT");
    assert_eq!(
        read_vps(default_root).unwrap_err(),
        "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must be an absolute path for vps_local storage."
    );
    assert_eq!(
        read_vps(vars(&format!("{root}/missing"))).unwrap_err(),
        "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must be an existing private directory for vps_local storage."
    );
    let file = dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    assert_eq!(
        read_vps(vars(file.to_str().unwrap())).unwrap_err(),
        "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must be a real directory for vps_local storage."
    );
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(
        assert_vps_local_storage_root(link.to_str().unwrap())
            .unwrap_err()
            .0,
        "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must be a real directory for vps_local storage."
    );
    // A trailing slash on a symlinked directory still names the link itself
    // after `path.resolve`.
    assert!(assert_vps_local_storage_root(&format!("{}/", link.to_str().unwrap())).is_err());
    for mode in [0o750, 0o705, 0o755] {
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(
            read_vps(vars(real.to_str().unwrap())).unwrap_err(),
            "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT must not grant group or world access.",
            "{mode:o}"
        );
    }
}

#[test]
fn configuration_health_reports_state() {
    let health = |vars: &[(&str, &str)]| {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        object_storage_configuration_health(|name| map.get(name).cloned())
    };
    assert_eq!(
        health(&[]),
        (
            ConfigurationState::Disabled,
            "Canonical object storage is disabled; compatibility stores remain authoritative."
                .to_owned()
        )
    );
    assert_eq!(
        health(BUNNY),
        (
            ConfigurationState::Configured,
            "Canonical object storage configuration is complete.".to_owned()
        )
    );
    assert_eq!(
        health(&[("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "x")]).0,
        ConfigurationState::Misconfigured
    );
}

#[test]
fn adapters_refuse_mismatched_configuration() {
    use wf_foundation::storage::s3::S3ObjectStorage;
    use wf_foundation::storage::vps_local::VpsLocalObjectStorage;

    let bunny = read(BUNNY).unwrap();
    assert_eq!(
        S3ObjectStorage::s3_compatible(&bunny).unwrap_err().0,
        "s3_compatible object storage requires a complete S3-compatible configuration."
    );
    let mut incomplete = bunny.clone();
    incomplete.bucket = None;
    assert_eq!(
        S3ObjectStorage::bunny(&incomplete).unwrap_err().0,
        "bunny_s3 object storage requires a complete S3-compatible configuration."
    );
    assert_eq!(
        VpsLocalObjectStorage::new(&bunny).unwrap_err().0,
        "VpsLocalObjectStorage requires required vps_local configuration."
    );
}

/// Differential check: the same environments through TypeScript's
/// `readObjectStorageConfig` (skipped when Node is unavailable).
#[test]
fn typescript_parity_for_configuration_table() {
    use serde_json::{Value, json};

    let dir = common::private_dir();
    let root = dir.path().to_str().unwrap().to_owned();
    let open = dir.path().join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(dir.path(), &link).unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();

    let to_map = |vars: &[(&str, &str)]| -> serde_json::Map<String, Value> {
        vars.iter()
            .map(|(k, v)| ((*k).to_owned(), Value::from(*v)))
            .collect()
    };
    let mut cases: Vec<serde_json::Map<String, Value>> = vec![
        to_map(&[]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "nope")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "\u{feff}local\u{a0}")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_REQUIRED", "True")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_REQUIRED", "true")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS", " +12.9x")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS", "0x10")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS", "-0")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PRESIGN_TTL_SECONDS", "1e21")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PREFIX", " /a/./b// ")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PREFIX", "a/../b")]),
        to_map(&[("WELLFRIEND_OBJECT_STORAGE_PREFIX", "\u{2028}")]),
        to_map(BUNNY),
        to_map(&with(
            BUNNY,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
                "https://DE-S3.storage.bunnycdn.com:443/",
            )],
        )),
        to_map(&with(
            BUNNY,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
                "https://de-s3.storage.bunnycdn.com.evil",
            )],
        )),
        to_map(&with(
            BUNNY,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
                "http://0x7f.0.0.1:9000",
            )],
        )),
        to_map(&with(
            BUNNY,
            &[("WELLFRIEND_OBJECT_STORAGE_ENDPOINT", "http://[0:0::1]:9000")],
        )),
        to_map(&with(
            BUNNY,
            &[("WELLFRIEND_OBJECT_STORAGE_ENDPOINT", "//nohost")],
        )),
        to_map(&with(
            BUNNY,
            &[("WELLFRIEND_OBJECT_STORAGE_SECRET_ACCESS_KEY", "")],
        )),
        to_map(&with(
            BUNNY,
            &[("WELLFRIEND_OBJECT_STORAGE_BUCKET", "Zone")],
        )),
        to_map(MINIO),
        to_map(&with(
            MINIO,
            &[("WELLFRIEND_OBJECT_STORAGE_READ_ONLY_ACCESS_KEY_ID", " ")],
        )),
        to_map(&with(
            MINIO,
            &[(
                "WELLFRIEND_OBJECT_STORAGE_ENDPOINT",
                "http://LOCALHOST:9000",
            )],
        )),
    ];
    for local_root in [
        root.clone(),
        format!("{root}/"),
        format!("{root}/x/.."),
        "relative/path".to_owned(),
        format!("{root}/missing"),
        open.to_str().unwrap().to_owned(),
        link.to_str().unwrap().to_owned(),
        file.to_str().unwrap().to_owned(),
    ] {
        let mut case = to_map(&[
            ("WELLFRIEND_OBJECT_STORAGE_PROVIDER", "vps_local"),
            ("WELLFRIEND_OBJECT_STORAGE_REQUIRED", "true"),
        ]);
        case.insert(
            "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT".into(),
            Value::from(local_root),
        );
        cases.push(case);
    }
    cases.push(to_map(&[(
        "WELLFRIEND_OBJECT_STORAGE_PROVIDER",
        "vps_local",
    )]));

    // QF-5222: the local roots live under this run's temporary directory.
    let Some(expected) =
        common::ts_oracle_volatile("config", &json!({ "cases": cases }), &[root.as_str()])
    else {
        return;
    };
    let expected = expected["results"].as_array().unwrap();
    assert_eq!(expected.len(), cases.len());
    for (case, expected) in cases.iter().zip(expected) {
        let actual = match ObjectStorageConfig::from_environment(|name| {
            case.get(name).and_then(Value::as_str).map(str::to_owned)
        }) {
            Ok(config) => json!({
                "provider": config.provider.as_str(),
                "required": config.required,
                "localRoot": config.local_root,
                "endpoint": config.endpoint,
                "region": config.region,
                "bucket": config.bucket,
                "prefix": config.prefix,
                "presignTtlSeconds": config.presign_ttl_seconds,
            }),
            Err(error) => json!({ "error": error.0 }),
        };
        assert_eq!(&actual, expected, "environment {case:?}");
    }
}
