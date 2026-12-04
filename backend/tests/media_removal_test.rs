use movie_harbor_api::entities::{media_asset, movie};
use movie_harbor_api::media::{
    LocalMediaStorage, MediaError, StorageEvent, StorageHooks,
    removal::{self, OwnedMedia},
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set, TransactionTrait};
use serde_json::json;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use uuid::Uuid;

mod support;

/// 为测试持有临时媒体目录，并在测试结束时清理。
struct TempRoot(PathBuf);

impl TempRoot {
    /// 在测试准备阶段创建临时媒体目录。
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("movie_harbor_removal_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl AsRef<Path> for TempRoot {
    /// 在测试文件操作时提供临时目录路径。
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    /// 在测试结束时清理测试创建的临时目录。
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 在删除测试前创建本地媒体存储和隔离临时目录。
async fn storage_fixture() -> (LocalMediaStorage, TempRoot) {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    (storage, root)
}

/// 在文件删除测试前写入指定内容并构造受控媒体身份。
async fn registered_file(root: &Path, storage_key: &str, bytes: &[u8]) -> OwnedMedia {
    let path = root.join(storage_key);
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&path, bytes).await.unwrap();
    OwnedMedia {
        asset_id: Uuid::new_v4(),
        storage_key: storage_key.to_owned(),
    }
}

/// 在数据库删除测试前登记指定存储键的媒体资产记录。
async fn registered_asset(
    db: &sea_orm::DatabaseConnection,
    storage_key: &str,
) -> media_asset::Model {
    media_asset::ActiveModel {
        id: Set(Uuid::new_v4()),
        storage_key: Set(storage_key.to_owned()),
        original_name: Set("asset.bin".into()),
        mime_type: Set("application/octet-stream".into()),
        byte_size: Set(1),
        purpose: Set("video".into()),
        checksum_sha256: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// 在恢复或清理断言前列出暂存操作目录。
async fn operation_directories(root: &Path) -> Vec<PathBuf> {
    let mut reader = tokio::fs::read_dir(root.join(".operations")).await.unwrap();
    let mut entries = Vec::new();
    while let Some(entry) = reader.next_entry().await.unwrap() {
        if entry.file_type().await.unwrap().is_dir() {
            entries.push(entry.path());
        }
    }
    entries
}

#[tokio::test]
/// 验证公共数据库辅助逻辑按媒体标识加载存储键，并删除对应资产记录。
async fn common_delete_helpers_load_and_delete_media_assets() {
    let database = support::TestDatabase::migrated("removal_common_database_helpers").await;
    let db = database.connection();
    let first = registered_asset(&db, "video/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.mp4").await;
    let second = registered_asset(&db, "video/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.mp4").await;

    let loaded = removal::load_owned_media(&db, &[first.id, second.id])
        .await
        .unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(
        loaded
            .iter()
            .any(|item| item.storage_key == first.storage_key)
    );

    removal::delete_media_assets(&db, &[first.id, second.id])
        .await
        .unwrap();
    assert!(
        media_asset::Entity::find_by_id(first.id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        media_asset::Entity::find_by_id(second.id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
/// 验证数据库操作失败时删除事务回滚并恢复暂存文件。
async fn common_delete_helpers_roll_back_and_restore_when_database_operation_fails() {
    let database = support::TestDatabase::migrated("removal_common_operation_failure").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let file = registered_file(
        root.as_ref(),
        "video/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.mp4",
        b"video",
    )
    .await;
    let staged = removal::stage(&storage, "delete-movie", std::slice::from_ref(&file))
        .await
        .unwrap();
    let inserted_id = Uuid::new_v4();
    let tx = db.begin().await.unwrap();
    media_asset::ActiveModel {
        id: Set(inserted_id),
        storage_key: Set("video/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.mp4".into()),
        original_name: Set("rolled-back.mp4".into()),
        mime_type: Set("video/mp4".into()),
        byte_size: Set(1),
        purpose: Set("video".into()),
        checksum_sha256: Set(None),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .unwrap();

    let result = removal::finish_delete_transaction(
        tx,
        staged,
        1,
        Err::<(), _>("injected database failure"),
    )
    .await;
    assert!(matches!(
        result,
        Err(removal::FinishDeleteError::Operation(
            "injected database failure"
        ))
    ));
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&file.storage_key))
            .await
            .unwrap(),
        b"video"
    );
    assert!(
        media_asset::Entity::find_by_id(inserted_id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
/// 验证删除事务提交并返回删除的媒体数量。
async fn common_delete_helpers_commit_and_return_deleted_media_count() {
    let database = support::TestDatabase::migrated("removal_common_commit").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let file = registered_file(
        root.as_ref(),
        "video/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.mp4",
        b"video",
    )
    .await;
    let staged = removal::stage(&storage, "delete-movie", std::slice::from_ref(&file))
        .await
        .unwrap();

    let deleted =
        removal::finish_delete_transaction::<()>(db.begin().await.unwrap(), staged, 3, Ok(()))
            .await
            .unwrap();
    assert_eq!(deleted, 3);
    assert!(!root.as_ref().join(&file.storage_key).exists());
    assert!(operation_directories(root.as_ref()).await.is_empty());
}

#[cfg(unix)]
/// 在暂存完成后使操作目录只读，以注入收尾故障。
struct MakeOperationReadOnlyAfterStage {
    root: PathBuf,
}

#[cfg(unix)]
impl StorageHooks for MakeOperationReadOnlyAfterStage {
    /// 在暂存重命名后将操作目录设为只读，触发提交后的收尾故障。
    fn on_event(&self, event: &StorageEvent) -> io::Result<()> {
        if matches!(event, StorageEvent::AfterStageRename(_)) {
            use std::os::unix::fs::PermissionsExt;

            let operation = std::fs::read_dir(self.root.join(".operations"))?
                .next()
                .expect("the removal operation exists")?
                .path();
            std::fs::set_permissions(operation, std::fs::Permissions::from_mode(0o500))?;
        }
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::test]
/// 验证提交后的清理故障被归类为收尾失败。
async fn common_delete_helpers_classify_post_commit_cleanup_failure_as_finalize() {
    use std::os::unix::fs::PermissionsExt;

    let database = support::TestDatabase::migrated("removal_common_finalize").await;
    let db = database.connection();
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize_with_hooks(
        root.as_ref(),
        Arc::new(MakeOperationReadOnlyAfterStage {
            root: root.as_ref().to_owned(),
        }),
    )
    .await
    .unwrap();
    let file = registered_file(
        root.as_ref(),
        "video/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.mp4",
        b"video",
    )
    .await;
    let staged = removal::stage(&storage, "delete-movie", std::slice::from_ref(&file))
        .await
        .unwrap();

    let result =
        removal::finish_delete_transaction::<()>(db.begin().await.unwrap(), staged, 1, Ok(()))
            .await;
    assert!(matches!(result, Err(removal::FinishDeleteError::Finalize)));
    let operation = operation_directories(root.as_ref())
        .await
        .into_iter()
        .next()
        .expect("the failed operation remains");
    assert!(operation.join("manifest.json").is_file());
    assert!(operation.join("00000000.data").is_file());
    std::fs::set_permissions(operation, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
/// 验证暂存删除可恢复或最终移除受控文件。
async fn staged_removal_can_restore_or_finish_owned_files() {
    let (storage, root) = storage_fixture().await;
    let asset = registered_file(
        root.as_ref(),
        "video/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.mp4",
        b"video",
    )
    .await;

    let staged = removal::stage(&storage, "delete-movie", std::slice::from_ref(&asset))
        .await
        .unwrap();
    assert!(!root.as_ref().join(&asset.storage_key).exists());
    staged.restore().await.unwrap();
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&asset.storage_key))
            .await
            .unwrap(),
        b"video"
    );

    let staged = removal::stage(&storage, "delete-movie", &[asset])
        .await
        .unwrap();
    staged.finish().await.unwrap();
    assert!(operation_directories(root.as_ref()).await.is_empty());
}

/// 在删除多个文件时注入第二次移动失败。
struct FailSecondMove {
    root: PathBuf,
    moves: AtomicUsize,
    saw_manifest: AtomicBool,
}

/// 在重命名后的目录同步阶段注入一次失败。
struct FailPostRenameSync {
    failed: AtomicBool,
}

impl StorageHooks for FailPostRenameSync {
    /// 在暂存后同步时按测试设置返回一次注入失败。
    fn fail_next_post_stage_sync(&self) -> bool {
        !self.failed.swap(true, Ordering::SeqCst)
    }
}

#[tokio::test]
/// 验证重命名后的同步失败会恢复当前文件。
async fn post_rename_sync_failure_restores_the_current_file() {
    let root = TempRoot::new();
    let hooks = Arc::new(FailPostRenameSync {
        failed: AtomicBool::new(false),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks)
        .await
        .unwrap();
    let asset = registered_file(
        root.as_ref(),
        "video/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.mp4",
        b"original-video",
    )
    .await;

    assert!(matches!(
        removal::stage(&storage, "delete-episode", std::slice::from_ref(&asset)).await,
        Err(MediaError::Io(_))
    ));
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&asset.storage_key))
            .await
            .unwrap(),
        b"original-video"
    );
    assert!(operation_directories(root.as_ref()).await.is_empty());
}

/// 在暂存故障中保留数据，以验证清单不会被错误清除。
struct LeaveResidualStagedData {
    root: PathBuf,
    failed: AtomicBool,
}

impl StorageHooks for LeaveResidualStagedData {
    /// 在暂存重命名后写入额外残留，验证关闭时保留清单。
    fn on_event(&self, event: &StorageEvent) -> io::Result<()> {
        if matches!(event, StorageEvent::AfterStageRename(_)) {
            let operation = std::fs::read_dir(self.root.join(".operations"))?
                .next()
                .expect("the removal operation exists")?
                .path();
            std::fs::write(operation.join("untracked.data"), b"residual")?;
        }
        Ok(())
    }

    /// 在暂存后同步时按测试设置返回一次注入失败。
    fn fail_next_post_stage_sync(&self) -> bool {
        !self.failed.swap(true, Ordering::SeqCst)
    }
}

#[tokio::test]
/// 验证暂存数据残留时关闭操作保留恢复清单。
async fn close_with_residual_staged_data_preserves_the_manifest() {
    let root = TempRoot::new();
    let storage_key = "video/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.mp4";
    let hooks = Arc::new(LeaveResidualStagedData {
        root: root.as_ref().to_owned(),
        failed: AtomicBool::new(false),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks)
        .await
        .unwrap();
    let asset = registered_file(root.as_ref(), storage_key, b"original-video").await;

    assert!(matches!(
        removal::stage(&storage, "delete-episode", &[asset]).await,
        Err(MediaError::Io(_))
    ));
    let operations = operation_directories(root.as_ref()).await;
    assert_eq!(operations.len(), 1);
    assert_eq!(
        tokio::fs::read(root.as_ref().join(storage_key))
            .await
            .unwrap(),
        b"original-video"
    );
    assert!(!operations[0].join("00000000.data").exists());
    assert_eq!(
        tokio::fs::read(operations[0].join("untracked.data"))
            .await
            .unwrap(),
        b"residual"
    );
    assert!(operations[0].join("manifest.json").is_file());
}

impl StorageHooks for FailSecondMove {
    /// 在暂存前记录清单是否存在，并在第二次移动前注入失败。
    fn on_event(&self, event: &StorageEvent) -> io::Result<()> {
        if let StorageEvent::BeforeStage(_) = event {
            let entries = std::fs::read_dir(self.root.join(".operations"))?;
            self.saw_manifest.store(
                entries
                    .filter_map(Result::ok)
                    .any(|entry| entry.path().join("manifest.json").is_file()),
                Ordering::SeqCst,
            );
            if self.moves.fetch_add(1, Ordering::SeqCst) == 1 {
                return Err(io::Error::other("injected second move failure"));
            }
        }
        Ok(())
    }
}

#[tokio::test]
/// 验证第二次移动失败会恢复第一个文件并清除操作目录。
async fn second_move_failure_restores_the_first_file_and_removes_the_operation() {
    let root = TempRoot::new();
    let hooks = Arc::new(FailSecondMove {
        root: root.as_ref().to_owned(),
        moves: AtomicUsize::new(0),
        saw_manifest: AtomicBool::new(false),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();
    let first = registered_file(
        root.as_ref(),
        "poster/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png",
        b"first",
    )
    .await;
    let second = registered_file(
        root.as_ref(),
        "video/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.mp4",
        b"second",
    )
    .await;

    assert!(matches!(
        removal::stage(&storage, "delete-series", &[first.clone(), second.clone()]).await,
        Err(MediaError::Io(_))
    ));
    assert!(hooks.saw_manifest.load(Ordering::SeqCst));
    assert_eq!(
        tokio::fs::read(root.as_ref().join(first.storage_key))
            .await
            .unwrap(),
        b"first"
    );
    assert_eq!(
        tokio::fs::read(root.as_ref().join(second.storage_key))
            .await
            .unwrap(),
        b"second"
    );
    assert!(operation_directories(root.as_ref()).await.is_empty());
}

#[tokio::test]
/// 验证暂存前拒绝非法路径和非普通文件而不移动任何文件。
async fn stage_rejects_invalid_and_non_regular_paths_before_moving_any_file() {
    let (storage, root) = storage_fixture().await;
    let good = registered_file(
        root.as_ref(),
        "poster/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png",
        b"png",
    )
    .await;
    let escaped = OwnedMedia {
        asset_id: Uuid::new_v4(),
        storage_key: "../outside".into(),
    };
    assert!(matches!(
        removal::stage(&storage, "delete-series", &[good.clone(), escaped]).await,
        Err(MediaError::InvalidStorageKey)
    ));
    assert!(root.as_ref().join(&good.storage_key).exists());

    let directory_key = "video/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.mp4";
    tokio::fs::create_dir_all(root.as_ref().join(directory_key))
        .await
        .unwrap();
    let directory = OwnedMedia {
        asset_id: Uuid::new_v4(),
        storage_key: directory_key.into(),
    };
    assert!(matches!(
        removal::stage(&storage, "delete-series", &[good.clone(), directory]).await,
        Err(MediaError::InvalidStorageKey)
    ));
    assert!(root.as_ref().join(&good.storage_key).exists());
    assert!(operation_directories(root.as_ref()).await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
/// 验证暂存前拒绝逃逸的符号链接而不移动文件。
async fn stage_rejects_a_symlink_escape_before_moving_any_file() {
    let (storage, root) = storage_fixture().await;
    let good = registered_file(
        root.as_ref(),
        "poster/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png",
        b"png",
    )
    .await;
    let outside = root.as_ref().with_extension("outside");
    std::fs::write(&outside, b"outside").unwrap();
    let link_key = "video/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.mp4";
    tokio::fs::create_dir_all(root.as_ref().join("video/bb"))
        .await
        .unwrap();
    std::os::unix::fs::symlink(&outside, root.as_ref().join(link_key)).unwrap();
    let linked = OwnedMedia {
        asset_id: Uuid::new_v4(),
        storage_key: link_key.into(),
    };

    assert!(matches!(
        removal::stage(&storage, "delete-series", &[good.clone(), linked]).await,
        Err(MediaError::InvalidStorageKey)
    ));
    assert!(root.as_ref().join(&good.storage_key).exists());
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    assert!(operation_directories(root.as_ref()).await.is_empty());
    let _ = std::fs::remove_file(outside);
}

#[tokio::test]
/// 验证缺失文件产生可重复执行的空删除操作。
async fn missing_files_are_idempotent_empty_operations() {
    let (storage, root) = storage_fixture().await;
    let missing = OwnedMedia {
        asset_id: Uuid::new_v4(),
        storage_key: "video/cc/cccccccccccccccccccccccccccccccc.mp4".into(),
    };

    removal::stage(&storage, "delete-episode", std::slice::from_ref(&missing))
        .await
        .unwrap()
        .restore()
        .await
        .unwrap();
    removal::stage(&storage, "delete-episode", std::slice::from_ref(&missing))
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();
    removal::stage(&storage, "delete-episode", &[missing])
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert!(operation_directories(root.as_ref()).await.is_empty());
}

#[tokio::test]
/// 验证恢复按数据库引用恢复或移除文件，重复执行保持幂等。
async fn recover_restores_referenced_files_and_finishes_unreferenced_files_idempotently() {
    let database = support::TestDatabase::migrated("removal_recover").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let referenced = registered_file(
        root.as_ref(),
        "poster/dd/dddddddddddddddddddddddddddddddd.png",
        b"referenced-poster",
    )
    .await;
    let discarded = registered_file(
        root.as_ref(),
        "video/ee/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.mp4",
        b"discarded-video",
    )
    .await;
    media_asset::ActiveModel {
        id: Set(referenced.asset_id),
        storage_key: Set(referenced.storage_key.clone()),
        original_name: Set("poster.png".into()),
        mime_type: Set("image/png".into()),
        byte_size: Set(17),
        purpose: Set("poster".into()),
        checksum_sha256: Set(None),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    movie::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Referenced movie".into()),
        poster_asset_id: Set(Some(referenced.asset_id)),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();

    drop(
        removal::stage(&storage, "replace-media", std::slice::from_ref(&referenced))
            .await
            .unwrap(),
    );
    drop(
        removal::stage(&storage, "delete-media", std::slice::from_ref(&discarded))
            .await
            .unwrap(),
    );
    assert!(!root.as_ref().join(&referenced.storage_key).exists());
    assert_eq!(operation_directories(root.as_ref()).await.len(), 2);

    removal::recover(&db, &storage).await.unwrap();
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&referenced.storage_key))
            .await
            .unwrap(),
        b"referenced-poster"
    );
    assert!(!root.as_ref().join(&discarded.storage_key).exists());
    assert!(operation_directories(root.as_ref()).await.is_empty());

    removal::recover(&db, &storage).await.unwrap();
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&referenced.storage_key))
            .await
            .unwrap(),
        b"referenced-poster"
    );
}

#[tokio::test]
/// 验证恢复拒绝清单中的逃逸存储键且不触及外部文件。
async fn recover_rejects_a_manifest_storage_key_escape_without_touching_external_files() {
    let database = support::TestDatabase::migrated("removal_escape").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let operation_id = Uuid::new_v4();
    let operation = root
        .as_ref()
        .join(".operations")
        .join(operation_id.simple().to_string());
    std::fs::create_dir(&operation).unwrap();
    std::fs::write(operation.join("00000000.data"), b"quarantined").unwrap();
    std::fs::write(
        operation.join("manifest.json"),
        serde_json::to_vec(&json!({
            "version": 1,
            "operation_id": operation_id,
            "reason": "hostile-manifest",
            "entries": [{
                "asset_id": Uuid::new_v4(),
                "storage_key": "../outside.mp4",
                "staged_name": "00000000.data"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let outside = root.as_ref().with_extension("outside.mp4");
    std::fs::write(&outside, b"outside").unwrap();

    assert!(matches!(
        removal::recover(&db, &storage).await,
        Err(MediaError::InvalidStorageKey)
    ));
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    assert!(operation.join("manifest.json").is_file());
    assert!(operation.join("00000000.data").is_file());
    let _ = std::fs::remove_file(outside);
}

#[tokio::test]
/// 验证恢复清理清单发布和关闭阶段的安全崩溃残留。
async fn recover_cleans_safe_manifest_publication_and_close_crash_residue() {
    let database = support::TestDatabase::migrated("removal_crash_residue").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let empty_after_mkdir = root
        .as_ref()
        .join(".operations")
        .join(Uuid::new_v4().simple().to_string());
    std::fs::create_dir(&empty_after_mkdir).unwrap();
    let interrupted_manifest = root
        .as_ref()
        .join(".operations")
        .join(Uuid::new_v4().simple().to_string());
    std::fs::create_dir(&interrupted_manifest).unwrap();
    std::fs::write(interrupted_manifest.join("manifest.part"), b"partial").unwrap();
    let empty_after_close = root
        .as_ref()
        .join(".operations")
        .join(Uuid::new_v4().simple().to_string());
    std::fs::create_dir(&empty_after_close).unwrap();

    removal::recover(&db, &storage).await.unwrap();
    assert!(!empty_after_mkdir.exists());
    assert!(!interrupted_manifest.exists());
    assert!(!empty_after_close.exists());
    removal::recover(&db, &storage).await.unwrap();
}

#[tokio::test]
/// 验证无清单但有暂存证据的操作会被保留。
async fn recover_retains_manifestless_operations_that_contain_staged_evidence() {
    let database = support::TestDatabase::migrated("removal_missing_manifest").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let operation = root
        .as_ref()
        .join(".operations")
        .join(Uuid::new_v4().simple().to_string());
    std::fs::create_dir(&operation).unwrap();
    std::fs::write(operation.join("00000000.data"), b"evidence").unwrap();

    assert!(removal::recover(&db, &storage).await.is_err());
    assert_eq!(
        std::fs::read(operation.join("00000000.data")).unwrap(),
        b"evidence"
    );
}

#[cfg(unix)]
#[tokio::test]
/// 验证恢复拒绝受引用的暂存符号链接且不发布该链接。
async fn recover_rejects_a_referenced_staged_symlink_without_publishing_it() {
    let database = support::TestDatabase::migrated("removal_staged_symlink").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let asset_id = Uuid::new_v4();
    let storage_key = format!(
        "poster/{}/{}.png",
        &asset_id.simple().to_string()[..2],
        asset_id.simple()
    );
    media_asset::ActiveModel {
        id: Set(asset_id),
        storage_key: Set(storage_key.clone()),
        original_name: Set("poster.png".into()),
        mime_type: Set("image/png".into()),
        byte_size: Set(8),
        purpose: Set("poster".into()),
        checksum_sha256: Set(None),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    movie::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Referenced symlink".into()),
        poster_asset_id: Set(Some(asset_id)),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    std::fs::create_dir_all(root.as_ref().join(&storage_key).parent().unwrap()).unwrap();
    let operation_id = Uuid::new_v4();
    let operation = root
        .as_ref()
        .join(".operations")
        .join(operation_id.simple().to_string());
    std::fs::create_dir(&operation).unwrap();
    let outside = root.as_ref().with_extension("symlink-target");
    std::fs::write(&outside, b"external").unwrap();
    std::os::unix::fs::symlink(&outside, operation.join("00000000.data")).unwrap();
    std::fs::write(
        operation.join("manifest.json"),
        serde_json::to_vec(&json!({
            "version": 1,
            "operation_id": operation_id,
            "reason": "hostile-staged-entry",
            "entries": [{
                "asset_id": asset_id,
                "storage_key": storage_key,
                "staged_name": "00000000.data"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(matches!(
        removal::recover(&db, &storage).await,
        Err(MediaError::InvalidStorageKey)
    ));
    assert!(!root.as_ref().join(&storage_key).exists());
    assert_eq!(std::fs::read(&outside).unwrap(), b"external");
    assert!(operation.join("manifest.json").is_file());
    assert!(operation.join("00000000.data").is_symlink());
    let _ = std::fs::remove_file(outside);
}

// Catches treating an unconsumed staged poster as an unreferenced file during interrupted cleanup.
#[tokio::test]
/// 验证清理事务回滚后恢复暂存海报引用对应文件。
async fn recover_restores_staged_poster_reference_after_cleanup_rollback() {
    let database = support::TestDatabase::migrated("removal_staged_poster").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let file = registered_file(
        root.as_ref(),
        "poster/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png",
        b"staged-poster",
    )
    .await;
    media_asset::ActiveModel {
        id: Set(file.asset_id),
        storage_key: Set(file.storage_key.clone()),
        original_name: Set("poster.png".into()),
        mime_type: Set("image/png".into()),
        byte_size: Set(13),
        purpose: Set("poster".into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    movie_harbor_api::entities::mcp_staged_poster::ActiveModel {
        id: Set(Uuid::new_v4()),
        token_hash: Set("staged-token-hash".into()),
        principal_hash: Set("principal".into()),
        asset_id: Set(file.asset_id),
        created_at: Set(chrono::Utc::now().fixed_offset()),
        expires_at: Set(chrono::Utc::now().fixed_offset()),
    }
    .insert(&db)
    .await
    .unwrap();
    drop(
        removal::stage(
            &storage,
            "expired-staged-poster",
            std::slice::from_ref(&file),
        )
        .await
        .unwrap(),
    );
    assert!(!root.as_ref().join(&file.storage_key).exists());
    removal::recover(&db, &storage).await.unwrap();
    assert_eq!(
        std::fs::read(root.as_ref().join(&file.storage_key)).unwrap(),
        b"staged-poster"
    );
    assert!(operation_directories(root.as_ref()).await.is_empty());
}

// COMMIT Err must leave durable evidence; a later recovery chooses restore or finish from final DB references.
#[tokio::test]
/// 验证提交结果未知时保留清单，等待依据数据库状态恢复。
async fn common_delete_commit_unknown_retains_manifest_until_database_state_recovery() {
    use sea_orm::ConnectionTrait;
    for final_reference_exists in [true, false] {
        let database = support::TestDatabase::migrated("removal_commit_unknown").await;
        let db = database.connection();
        let (storage, root) = storage_fixture().await;
        let file = registered_file(
            root.as_ref(),
            "poster/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png",
            b"poster-evidence",
        )
        .await;
        media_asset::ActiveModel {
            id: Set(file.asset_id),
            storage_key: Set(file.storage_key.clone()),
            original_name: Set("poster.png".into()),
            mime_type: Set("image/png".into()),
            byte_size: Set(15),
            purpose: Set("poster".into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let content = movie::ActiveModel {
            id: Set(Uuid::new_v4()),
            name: Set("Commit uncertainty".into()),
            poster_asset_id: Set(Some(file.asset_id)),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        db.execute_unprepared("CREATE FUNCTION reject_delete_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_delete_commit AFTER DELETE ON movie DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_delete_commit()").await.unwrap();
        // 上面的延迟触发器将删除错误推迟到 COMMIT，以测试提交结果未知时的处理。
        // 先暂存文件再执行数据库删除，才能检查错误后隔离区和清单是否保留。
        let staged = removal::stage(&storage, "commit-unknown", std::slice::from_ref(&file))
            .await
            .unwrap();
        let tx = db.begin().await.unwrap();
        movie::Entity::delete_by_id(content.id)
            .exec(&tx)
            .await
            .unwrap();
        media_asset::Entity::delete_by_id(file.asset_id)
            .exec(&tx)
            .await
            .unwrap();
        // 触发 COMMIT 错误后必须保留暂存文件和清单，等待查询最终数据库状态。
        let result =
            removal::finish_delete_transaction::<sea_orm::DbErr>(tx, staged, 1, Ok(())).await;
        assert!(matches!(result, Err(removal::FinishDeleteError::Commit)));
        assert!(
            !root.as_ref().join(&file.storage_key).exists(),
            "COMMIT Err must retain quarantine instead of restoring without knowing the final DB outcome"
        );
        let operations = operation_directories(root.as_ref()).await;
        assert_eq!(operations.len(), 1);
        assert!(operations[0].join("manifest.json").is_file());
        assert!(operations[0].join("00000000.data").is_file());
        db.execute_unprepared("DROP TRIGGER reject_delete_commit ON movie")
            .await
            .unwrap();
        if !final_reference_exists {
            // 手动删除引用和资产，模拟客户端看到错误后删除实际上已提交的另一种最终状态。
            movie::Entity::delete_by_id(content.id)
                .exec(&db)
                .await
                .unwrap();
            media_asset::Entity::delete_by_id(file.asset_id)
                .exec(&db)
                .await
                .unwrap();
        }
        // 按最终引用恢复或删除隔离文件，再验证两种状态均清理完成清单。
        removal::recover(&db, &storage).await.unwrap();
        assert_eq!(
            root.as_ref().join(&file.storage_key).is_file(),
            final_reference_exists
        );
        assert!(operation_directories(root.as_ref()).await.is_empty());
        if final_reference_exists {
            assert_eq!(
                std::fs::read(root.as_ref().join(&file.storage_key)).unwrap(),
                b"poster-evidence"
            );
        }
    }
}

#[tokio::test]
/// 验证 SSA 字幕接受现有持久清单协议并在旧关联保留时恢复原字节。
async fn recover_restores_ssa_subtitle_referenced_by_a_movie() {
    use sea_orm::ConnectionTrait;

    let database = support::TestDatabase::migrated("removal_subtitle_recover").await;
    let db = database.connection();
    let (storage, root) = storage_fixture().await;
    let bytes = b"[Script Info]\nScriptType: v4.00\n[Events]\n";
    let file = registered_file(
        root.as_ref(),
        "subtitle/ab/ab000000000000000000000000000001.ssa",
        bytes,
    )
    .await;
    db.execute_unprepared(&format!(
        "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose)
         VALUES ('{}', '{}', 'original.ssa', 'text/x-ssa', {}, 'subtitle');
         INSERT INTO movie (id, name, subtitle_asset_id) VALUES (gen_random_uuid(), 'Movie', '{}')",
        file.asset_id,
        file.storage_key,
        bytes.len(),
        file.asset_id,
    ))
    .await
    .unwrap();
    // 模拟进程在数据库写入前退出，启动时必须根据既有绑定恢复原文件。
    drop(
        removal::stage(&storage, "replace-media", std::slice::from_ref(&file))
            .await
            .unwrap(),
    );
    let path = root.as_ref().join(&file.storage_key);
    assert!(!path.exists());
    removal::recover(&db, &storage).await.unwrap();
    assert_eq!(tokio::fs::read(path).await.unwrap(), bytes);
    assert!(operation_directories(root.as_ref()).await.is_empty());
}
