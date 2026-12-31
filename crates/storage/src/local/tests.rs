// ABOUTME: Tests local storage filesystem behavior, locking, metadata, and repository cleanup.
// ABOUTME: Covers eager and streamed directory listings against transient internal metadata paths.
#![allow(clippy::expect_used, clippy::panic, clippy::todo, clippy::unwrap_used)]
use super::*;
use crate::{
    StaticStorageFactory, StorageConfig, StorageConfigInner, StorageTypeConfig,
    fs::{FileContent, FileType, generate_from_bytes},
    local::{LocalConfig, LocalStorageFactory, LocalStorageInner},
    testing::storage::TestingStorage,
};
use fs2::FileExt;
use futures::StreamExt;
use nr_core::storage::StoragePath;
use tempfile::tempdir;
use tokio::time::{Duration, sleep};
use tracing::warn;
use uuid::Uuid;

#[tokio::test]
async fn rejects_paths_that_escape_repository_root() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;
    let repository = Uuid::new_v4();
    let outside = temp.path().join("outside.txt");
    std::fs::write(&outside, b"sentinel")?;

    let result = storage
        .save_file(
            repository,
            FileContent::from(b"overwrite".as_slice()),
            &StoragePath::from("../outside.txt"),
        )
        .await;

    assert!(result.is_err());
    assert_eq!(std::fs::read(&outside)?, b"sentinel");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlink_paths_that_escape_repository_root() -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;

    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;
    let repository = Uuid::new_v4();
    let outside = temp.path().join("outside");
    let repository_root = temp.path().join(repository.to_string());
    std::fs::create_dir_all(&outside)?;
    std::fs::create_dir_all(&repository_root)?;
    std::fs::write(outside.join("sentinel.txt"), b"sentinel")?;
    symlink(&outside, repository_root.join("link"))?;

    let result = storage
        .save_file(
            repository,
            FileContent::from(b"overwrite".as_slice()),
            &StoragePath::from("link/sentinel.txt"),
        )
        .await;

    assert!(result.is_err());
    assert_eq!(std::fs::read(outside.join("sentinel.txt"))?, b"sentinel");
    Ok(())
}

#[tokio::test]
pub async fn generic_test() -> anyhow::Result<()> {
    let Some(config) = crate::testing::start_storage_test("Local")? else {
        warn!("Local Storage Test Skipped");
        return Ok(());
    };
    let local_storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(config).await?;
    let testing_storage = TestingStorage::new(local_storage);
    crate::testing::tests::full_test(testing_storage).await?;

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_file_waits_for_lock_without_truncating() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository = Uuid::new_v4();
    let location = StoragePath::from("locks/save.bin");
    let file_path = storage.get_path(&repository, &location);
    if let Some(parent) = file_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&file_path, b"original")?;

    let guard_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&file_path)?;
    guard_file.lock_exclusive()?;

    let storage_clone = storage.clone();
    let location_clone = location.clone();
    let handle = tokio::spawn(async move {
        storage_clone
            .save_file(
                repository,
                FileContent::from(b"replacement".as_slice()),
                &location_clone,
            )
            .await
            .unwrap();
    });

    sleep(Duration::from_millis(50)).await;
    assert!(
        !handle.is_finished(),
        "save_file should wait for the OS lock to release"
    );

    // If save_file truncates the file before taking the lock, the content will already be gone.
    let content_during_lock = std::fs::read(&file_path)?;
    assert_eq!(
        content_during_lock, b"original",
        "save_file must not truncate an in-use file before acquiring the lock"
    );

    guard_file.unlock()?;
    drop(guard_file);
    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("save_file should complete once the lock is released")
        .unwrap();

    let content_after = std::fs::read(&file_path)?;
    assert_eq!(
        content_after, b"replacement",
        "save_file should replace the content once it acquires the lock"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn append_waits_for_lock_release() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository = Uuid::new_v4();
    let location = StoragePath::from("locks/blob.bin");
    let file_path = storage.get_path(&repository, &location);
    if let Some(parent) = file_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let guard_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file_path)?;
    guard_file.lock_exclusive()?;

    let storage_clone = storage.clone();
    let location_clone = location.clone();
    let handle = tokio::spawn(async move {
        storage_clone
            .append_file(
                repository,
                FileContent::from(vec![1u8; 16]),
                &location_clone,
            )
            .await
            .unwrap();
    });

    sleep(Duration::from_millis(50)).await;
    assert!(
        !handle.is_finished(),
        "append_file should wait for the OS lock to release"
    );

    guard_file.unlock()?;
    drop(guard_file);
    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("append_file should complete once the lock is released")
        .unwrap();
    Ok(())
}

#[tokio::test]
async fn metadata_updates_wait_instead_of_dropping() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
    let (shutdown_tx, _shutdown_rx) = tokio::sync::oneshot::channel();

    let inner = LocalStorageInner {
        config: LocalConfig {
            path: temp.path().to_path_buf(),
        },
        storage_config: StorageConfigInner::test_config(),
        shutdown_signal: Mutex::new(Some(shutdown_tx)),
        meta_update_sender: sender,
    };

    let target = temp.path().join("repo/pkg/file.bin");
    let parent = target.parent().unwrap().to_path_buf();

    let receiver_task = tokio::spawn(async move {
        sleep(Duration::from_millis(100)).await;
        let mut seen = Vec::new();
        while let Some(path) = receiver.recv().await {
            seen.push(path);
            if seen.len() >= 2 {
                break;
            }
        }
        seen
    });

    let updated = inner
        .update_meta_and_parent_metas(&target, None)
        .await
        .expect("metadata updates should succeed");

    assert_eq!(updated, 2, "both file and parent updates must be queued");

    let seen = receiver_task.await.unwrap();
    assert!(seen.contains(&target));
    assert!(seen.contains(&parent));

    Ok(())
}

#[tokio::test]
async fn cached_long_file_names_save_meta_and_report_information() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository = Uuid::new_v4();
    let wheel_name = format!("{}-1.0.0-py3-none-any.whl", "a".repeat(200));
    assert_eq!(wheel_name.len(), 223, "fixture name matches issue #30");
    let location = StoragePath::from(wheel_name);
    let file_path = storage.get_path(&repository, &location);
    std::fs::create_dir_all(file_path.parent().expect("artifact parent"))?;
    let payload = b"cached wheel payload";
    std::fs::write(&file_path, payload)?;

    let meta_path = file_path.with_extension("whl.nr-meta");
    assert!(!meta_path.exists(), "fixture starts without a sidecar");

    for lookup in 0..2 {
        let info = storage
            .get_file_information(repository, &location)
            .await?
            .expect("cached artifact should exist");
        let FileType::File(file) = info.file_type else {
            panic!("wheel should be a file (lookup {lookup})");
        };
        assert_eq!(file.file_size, payload.len() as u64);
        assert_eq!(file.file_hash, generate_from_bytes(payload));
        assert!(
            meta_path.exists(),
            "sidecar should exist after lookup {lookup}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn repository_size_bytes_counts_regular_files() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository = Uuid::new_v4();
    let repo_root = temp.path().join(repository.to_string());
    let nested = repo_root.join("nested");
    std::fs::create_dir_all(&nested)?;
    std::fs::write(repo_root.join("alpha.bin"), vec![0u8; 10])?;
    std::fs::write(nested.join("beta.bin"), vec![0u8; 25])?;
    std::fs::write(repo_root.join(".nr-meta"), vec![0u8; 100])?;
    std::fs::write(nested.join("beta.bin.nr-meta"), vec![0u8; 100])?;

    let size = storage.repository_size_bytes(repository).await?;

    assert_eq!(
        size, 35,
        "only regular files should be counted, meta files are ignored"
    );

    Ok(())
}

#[tokio::test]
async fn repository_size_bytes_missing_repo_returns_zero() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository = Uuid::new_v4();
    let size = storage.repository_size_bytes(repository).await?;
    assert_eq!(size, 0);

    Ok(())
}

#[tokio::test]
async fn delete_repository_removes_all_files() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository = Uuid::new_v4();
    let paths = [
        StoragePath::from("packages/file.bin"),
        StoragePath::from("packages/nested/inner.txt"),
    ];

    for path in &paths {
        storage
            .save_file(repository, FileContent::from(b"payload".as_slice()), path)
            .await?;
        assert!(storage.file_exists(repository, path).await?);
    }

    let repository_root = temp.path().join(repository.to_string());
    assert!(
        repository_root.exists(),
        "repository root must exist before deletion"
    );

    storage.delete_repository(repository).await?;

    assert!(
        !repository_root.exists(),
        "repository directory should be removed"
    );
    for path in &paths {
        assert!(!storage.file_exists(repository, path).await?);
    }

    Ok(())
}

#[tokio::test]
async fn delete_repository_is_idempotent_for_missing_repo() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository_without_files = Uuid::new_v4();
    storage.delete_repository(repository_without_files).await?;

    let preserved_repository = Uuid::new_v4();
    let path = StoragePath::from("keep/me.txt");
    storage
        .save_file(
            preserved_repository,
            FileContent::from(b"keep".as_slice()),
            &path,
        )
        .await?;

    storage.delete_repository(repository_without_files).await?;

    assert!(storage.file_exists(preserved_repository, &path).await?);

    Ok(())
}

#[tokio::test]
async fn directory_entries_are_relative_to_repository_root() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    std::fs::create_dir_all(root.join("alpha/beta"))?;
    std::fs::write(root.join("alpha/file.txt"), b"data")?;
    std::fs::write(root.join("root.bin"), b"payload")?;

    let entries = super::LocalStorage::directory_entries(root).await?;

    let expected = vec![
        std::path::PathBuf::from("alpha"),
        std::path::PathBuf::from("alpha/beta"),
        std::path::PathBuf::from("alpha/file.txt"),
        std::path::PathBuf::from("root.bin"),
    ];
    assert_eq!(entries, expected);

    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn open_folder_ignores_disappeared_temporary_metadata_files() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository = Uuid::new_v4();
    let repository_root = temp.path().join(repository.to_string());
    std::fs::create_dir_all(&repository_root)?;
    std::os::unix::fs::symlink(
        repository_root.join("metadata-already-renamed"),
        repository_root.join(".nr-meta.tmp-race.nr-meta"),
    )?;

    let directory = storage
        .open_file(repository, &StoragePath::default())
        .await?
        .expect("repository directory should exist");

    assert!(directory.directory().expect("directory").0.is_empty());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn directory_stream_ignores_disappeared_temporary_metadata_files() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;

    let repository = Uuid::new_v4();
    let repository_root = temp.path().join(repository.to_string());
    std::fs::create_dir_all(&repository_root)?;
    std::os::unix::fs::symlink(
        repository_root.join("metadata-already-renamed"),
        repository_root.join(".nr-meta.tmp-race.nr-meta"),
    )?;

    let mut stream = storage
        .stream_directory(repository, &StoragePath::default())
        .await?
        .expect("repository directory should exist");

    let mut entries = 0;
    while let Some(entry) = stream.next().await {
        assert!(entry?.is_none());
        entries += 1;
    }
    assert_eq!(entries, 2);
    Ok(())
}

#[tokio::test]
async fn open_content_preserves_path_checks_without_generating_a_sidecar() -> anyhow::Result<()> {
    use tokio::io::AsyncReadExt;
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;
    let repository = Uuid::new_v4();
    let root = temp.path().join(repository.to_string());
    std::fs::create_dir(&root)?;
    let path = StoragePath::from("provider.zip");
    assert!(storage.open_content(repository, &path).await?.is_none());
    assert!(
        storage
            .open_content(repository, &StoragePath::from("../outside"))
            .await
            .is_err()
    );
    std::fs::write(root.join("provider.zip"), b"provider")?;
    let mut file = storage.open_content(repository, &path).await?.unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await?;
    assert_eq!(bytes, b"provider");
    assert_eq!(std::fs::read_dir(root)?.count(), 1);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn move_and_delete_hidden_staging_files_skip_sidecar_meta_cleanup() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let storage =
        <LocalStorageFactory as StaticStorageFactory>::create_storage_from_config(StorageConfig {
            storage_config: StorageConfigInner::test_config(),
            type_config: StorageTypeConfig::Local(LocalConfig {
                path: temp.path().to_path_buf(),
            }),
        })
        .await?;
    let repository = Uuid::new_v4();
    let root = temp.path().join(repository.to_string());
    let staging = StoragePath::from("cache/archive.tar.gz.stage.nr-meta");
    let final_path = StoragePath::from("cache/archive.tar.gz");

    storage
        .save_file(
            repository,
            FileContent::Content(b"payload".to_vec()),
            &staging,
        )
        .await?;
    // If LocalStorage tries to delete a sidecar for a hidden `.nr-meta` file,
    // `remove_file` on this directory will fail with EISDIR.
    let bogus_meta_for_staging = root.join("cache/archive.tar.gz.stage.nr-meta.nr-meta");
    std::fs::create_dir_all(&bogus_meta_for_staging)?;

    assert!(storage.move_file(repository, &staging, &final_path).await?);
    assert!(root.join("cache/archive.tar.gz").exists());
    assert!(!root.join("cache/archive.tar.gz.stage.nr-meta").exists());
    assert!(storage.open_file(repository, &final_path).await?.is_some());

    let orphan = StoragePath::from("cache/orphan.stage.nr-meta");
    storage
        .save_file(
            repository,
            FileContent::Content(b"orphan".to_vec()),
            &orphan,
        )
        .await?;
    let bogus_meta_for_orphan = root.join("cache/orphan.stage.nr-meta.nr-meta");
    std::fs::create_dir_all(&bogus_meta_for_orphan)?;

    assert!(storage.delete_file(repository, &orphan).await?);
    assert!(!root.join("cache/orphan.stage.nr-meta").exists());
    Ok(())
}
