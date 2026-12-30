//! Scenario test: a real rclone, with a local folder as the cloud. It needs no login.

use std::collections::HashMap;

use crate::storage::{
    CloudTransport, DestinationSessionPublic, DestinationType, RcloneTransport, SyncConfig,
    delete_vault_from_cloud,
};
use crate::tests::bundled_rclone::bundled_rclone;

#[tokio::test]
async fn test_rclone_transport_round_trip_with_local_remote() {
    let rclone = bundled_rclone();
    let temp = tempfile::tempdir().expect("tempdir should be created");
    let remote_name = format!("arx-runa-test-{}", uuid::Uuid::new_v4());
    let config_path = temp.path().join("rclone.conf");
    let remote_root_dir = temp.path().join("remote-root");
    let bucket_dir = remote_root_dir.join("bucket");
    tokio::fs::create_dir_all(&bucket_dir)
        .await
        .expect("bucket directory should be created");

    let status = tokio::process::Command::new(&rclone)
        .arg("config")
        .arg("create")
        .arg(&remote_name)
        // Not "local": that has no setting for a folder, and would write in the current one.
        .arg("alias")
        .arg(format!("remote={}", remote_root_dir.display()))
        .arg("--non-interactive")
        .arg("--config")
        .arg(&config_path)
        .status()
        .await
        .expect("rclone config create should execute");
    assert!(status.success(), "rclone config create failed");

    let destination = DestinationSessionPublic {
        destination_id: uuid::Uuid::new_v4().hyphenated().to_string(),
        label: "integration".to_owned(),
        destination_type: DestinationType::Cloud,
        rclone_remote_name: remote_name,
        bucket: "bucket".to_owned(),
        path_prefix: "vault".to_owned(),
        is_primary: true,
    };
    let transport = RcloneTransport::new(
        rclone,
        config_path.clone(),
        &destination,
        SyncConfig {
            max_concurrent: 1,
            operation_timeout_seconds: 60,
        },
    )
    .expect("transport should be constructed");

    let upload_source = temp.path().join("upload.bin");
    let download_target = temp.path().join("download.bin");
    tokio::fs::write(&upload_source, b"integration-bytes")
        .await
        .expect("upload source should be written");

    // The folder of the storage isn't there yet. For so many files, rclone lists it.
    let many: Vec<String> = (0..300).map(|index| format!("vault/{index}")).collect();
    let found = transport
        .look_up(&many)
        .await
        .expect("a missing folder is no error");
    assert!(found.is_empty());

    transport
        .upload_blob(&upload_source, "round-trip/test.blob")
        .await
        .expect("upload should succeed");
    let listed = transport
        .list_blobs("round-trip")
        .await
        .expect("list should succeed");
    assert!(!listed.is_empty(), "list should include uploaded object");
    let paths = ["round-trip/test.blob", "round-trip/none", "none/none"].map(str::to_owned);
    let found = transport
        .look_up(&paths)
        .await
        .expect("a missing file is no error");
    let size = b"integration-bytes".len() as u64;
    assert_eq!(found, HashMap::from([(paths[0].clone(), Some(size))]));

    transport
        .download_blob("round-trip/test.blob", &download_target)
        .await
        .expect("download should succeed");
    assert_eq!(
        tokio::fs::read(&download_target).await.unwrap(),
        b"integration-bytes"
    );

    // A list of files often replaces one of the same size, and some storages keep no times. rclone must copy
    // it anyway, in both directions.
    let sent_at = std::fs::metadata(&upload_source)
        .unwrap()
        .modified()
        .unwrap();
    std::fs::write(&upload_source, b"INTEGRATION-BYTES").unwrap();
    let file = std::fs::File::options().write(true).open(&upload_source);
    file.unwrap().set_modified(sent_at).unwrap();
    transport
        .upload_blob(&upload_source, "round-trip/test.blob")
        .await
        .expect("upload should succeed");
    transport
        .download_blob("round-trip/test.blob", &download_target)
        .await
        .expect("download should succeed");
    let replaced = std::fs::read(&download_target).unwrap();
    assert_eq!(replaced, b"INTEGRATION-BYTES");

    transport
        .delete_for_good("round-trip/test.blob")
        .await
        .expect("delete should succeed");

    // The manifest of an unfinished key change is found by its name in the list of files.
    let users_file = "manifest/manifest-backup-old.blob";
    for remote_path in [
        "vault-header.json",
        "manifest/manifest-backup.blob",
        "manifest/manifest-backup-0123456789abcdef.blob",
        users_file,
        &format!("vault/{}.blob", uuid::Uuid::new_v4()),
    ] {
        transport
            .upload_blob(&upload_source, remote_path)
            .await
            .expect("upload should succeed");
    }
    let report = delete_vault_from_cloud(&transport)
        .await
        .expect("the vault should be deleted");
    assert!(report.manifest_backup_deleted);
    assert_eq!(
        transport.list_blobs("").await.expect("list should succeed"),
        [users_file]
    );
}
