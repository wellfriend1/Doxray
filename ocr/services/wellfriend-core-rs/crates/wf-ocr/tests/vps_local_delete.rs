//! QF-2592: deleting a job's files (`DELETE /jobs/{id}`, retention) and an
//! account's files (erasure) on the VPS-local object store. Listing by the
//! directory prefix `ocr/{userId}/{jobId}/` failed there ("Object storage
//! key must be a traversal-safe relative path"), so nothing was deleted.

use bytes::Bytes;
use wf_foundation::storage::config::ObjectStorageConfig;
use wf_foundation::storage::vps_local::VpsLocalObjectStorage;
use wf_foundation::storage::{ObjectStorage, PutObject};
use wf_ocr::store;

fn local_store() -> (VpsLocalObjectStorage, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "wf-ocr-vps-delete-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    // The store refuses a root other users can read.
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&root)
        .unwrap();
    let path = root.to_str().unwrap().to_owned();
    let config = ObjectStorageConfig::from_environment(move |name| match name {
        "WELLFRIEND_OBJECT_STORAGE_PROVIDER" => Some("vps_local".into()),
        "WELLFRIEND_OBJECT_STORAGE_REQUIRED" => Some("true".into()),
        "WELLFRIEND_OBJECT_STORAGE_LOCAL_ROOT" => Some(path.clone()),
        _ => None,
    })
    .unwrap();
    (VpsLocalObjectStorage::new(&config).unwrap(), root)
}

async fn put(storage: &VpsLocalObjectStorage, key: &str) {
    storage
        .put_object(PutObject {
            key: key.into(),
            body: Bytes::from_static(b"page"),
            content_type: "image/png".into(),
            cache_control: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn job_and_account_files_are_deleted_on_the_vps_local_store() {
    let (storage, root) = local_store();
    put(&storage, "ocr/u_1/ocrjob_a/input/page.png").await;
    put(&storage, "ocr/u_1/ocrjob_a/output/result.json").await;
    put(&storage, "ocr/u_1/ocrjob_ab/input/page.png").await;
    put(&storage, "ocr/u_2/ocrjob_c/input/page.png").await;

    let prefix = store::job_prefix("u_1", "ocrjob_a").unwrap();
    assert_eq!(store::delete_prefix(&storage, &prefix).await.unwrap(), 2);
    assert!(
        storage
            .head_object("ocr/u_1/ocrjob_a/input/page.png")
            .await
            .unwrap()
            .is_none()
    );
    // A job whose id starts with the deleted one's keeps its files.
    assert!(
        storage
            .head_object("ocr/u_1/ocrjob_ab/input/page.png")
            .await
            .unwrap()
            .is_some()
    );

    assert_eq!(
        store::delete_user_objects(&storage, "u_1").await.unwrap(),
        1
    );
    assert!(
        storage
            .head_object("ocr/u_1/ocrjob_ab/input/page.png")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        storage
            .head_object("ocr/u_2/ocrjob_c/input/page.png")
            .await
            .unwrap()
            .is_some()
    );
    let _ = std::fs::remove_dir_all(root);
}
