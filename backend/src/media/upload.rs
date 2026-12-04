use super::{
    ChunkSource, LocalMediaStorage, MediaError, StoredFile,
    removal::{self, OwnedMedia, RemovalSession, StagedOperation},
    validation::{MediaKind, UploadPolicy},
};
use crate::entities::{episode, media_asset, movie, season, series};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, QuerySelect, Set, sea_query::Expr,
};
use serde::Serialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
/// 附件目标槽位，供上传或移除流程选择媒体类型和并发版本。
pub enum AttachmentTarget {
    MoviePoster {
        id: Uuid,
        version: i64,
    },
    MovieVideo {
        id: Uuid,
        version: i64,
    },
    /// 电影的可选字幕槽位按电影版本写入。
    MovieSubtitle {
        id: Uuid,
        version: i64,
    },
    SeriesPoster {
        id: Uuid,
        version: i64,
    },
    EpisodeVideo {
        id: Uuid,
        version: i64,
        series_version: Option<i64>,
    },
    /// 单集的可选字幕槽位同时校验单集版本和父剧版本。
    EpisodeSubtitle {
        id: Uuid,
        version: i64,
        series_version: i64,
    },
}

impl AttachmentTarget {
    /// 在读写附件前根据目标槽位选择媒体类型。
    pub(crate) fn kind(self) -> MediaKind {
        match self {
            Self::MoviePoster { .. } | Self::SeriesPoster { .. } => MediaKind::Poster,
            Self::MovieVideo { .. } | Self::EpisodeVideo { .. } => MediaKind::Video,
            Self::MovieSubtitle { .. } | Self::EpisodeSubtitle { .. } => MediaKind::Subtitle,
        }
    }

    /// 在准备附件写入时取得目标内容的预期版本。
    fn expected_version(self) -> i64 {
        match self {
            Self::MoviePoster { version, .. }
            | Self::MovieVideo { version, .. }
            | Self::MovieSubtitle { version, .. }
            | Self::SeriesPoster { version, .. }
            | Self::EpisodeVideo { version, .. }
            | Self::EpisodeSubtitle { version, .. } => version,
        }
    }
}

/// 同一请求的数据库登记信息，供最终事务创建资产和切换槽位。
struct AttachmentMetadata {
    id: Uuid,
    target: AttachmentTarget,
    original_name: String,
}

/// 单集暂时只持有分片；整剧海报和电影媒体沿用已完成正式提升的上传结果。
enum AttachmentFile {
    EpisodePart(super::storage::ValidatedUpload),
    Stored(StoredFile),
}

/// 已通过格式校验的附件及本地锁，待完整 multipart 和最终事务确认后提交。
pub(crate) struct PendingAttachment {
    metadata: AttachmentMetadata,
    file: AttachmentFile,
    storage: LocalMediaStorage,
}

/// 已提交附件结果，供路由返回资产与更新后的版本。
pub(crate) struct CommittedAttachment {
    pub asset: media_asset::Model,
    pub version: i64,
    pub series_version: Option<i64>,
}

/// 槽位变更结果，供附件提交与字幕移除接口返回更新后的版本。
#[derive(Serialize)]
pub(crate) struct SwitchOutcome {
    version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    series_version: Option<i64>,
}

/// 在需要独立登记新媒体时写入文件并创建资产记录。
pub async fn store_new_asset<S: ChunkSource + Send>(
    db: &DatabaseConnection,
    storage: &LocalMediaStorage,
    kind: MediaKind,
    original_name: &str,
    declared_mime: &str,
    policy: &UploadPolicy,
    source: S,
) -> Result<media_asset::Model, MediaError> {
    store_new_asset_with_registration(
        db,
        storage,
        kind,
        original_name,
        declared_mime,
        policy,
        source,
        |_, _| Box::pin(async { Ok(()) }),
    )
    .await
}

/// Registers the asset and its caller-owned persistent reference atomically.
#[allow(clippy::too_many_arguments)]
/// 在新媒体需附带持久引用时将资产和调用方登记操作放入同一事务。
pub async fn store_new_asset_with_registration<S, F>(
    db: &DatabaseConnection,
    storage: &LocalMediaStorage,
    kind: MediaKind,
    original_name: &str,
    declared_mime: &str,
    policy: &UploadPolicy,
    source: S,
    register: F,
) -> Result<media_asset::Model, MediaError>
where
    S: ChunkSource + Send,
    F: for<'a> FnOnce(
            &'a DatabaseTransaction,
            &'a media_asset::Model,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), MediaError>> + Send + 'a>,
        > + Send,
{
    let pending =
        prepare_new_asset(storage, kind, original_name, declared_mime, policy, source).await?;
    // 文件校验成功后再登记数据库引用，登记失败由收尾流程保留或处理恢复标记。
    register_new_asset(db, pending, register).await
}

/// 待登记的新资产，供文件写入完成后进入数据库登记。
pub(crate) struct PreparedNewAsset {
    id: Uuid,
    kind: MediaKind,
    original_name: String,
    stored: StoredFile,
}

/// 在登记新媒体前流式写入并校验文件，返回待登记资产。
pub(crate) async fn prepare_new_asset<S: ChunkSource + Send>(
    storage: &LocalMediaStorage,
    kind: MediaKind,
    original_name: &str,
    declared_mime: &str,
    policy: &UploadPolicy,
    source: S,
) -> Result<PreparedNewAsset, MediaError> {
    let id = Uuid::new_v4();
    let stored = storage
        .store(id, kind, original_name, declared_mime, policy, source)
        .await?;
    Ok(PreparedNewAsset {
        id,
        kind,
        original_name: original_name.to_owned(),
        stored,
    })
}

/// 在文件准备完成后事务登记资产及引用，并根据提交结果保留或完成恢复标记。
pub(crate) async fn register_new_asset<F>(
    db: &DatabaseConnection,
    pending: PreparedNewAsset,
    register: F,
) -> Result<media_asset::Model, MediaError>
where
    F: for<'a> FnOnce(
            &'a DatabaseTransaction,
            &'a media_asset::Model,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), MediaError>> + Send + 'a>,
        > + Send,
{
    let PreparedNewAsset {
        id,
        kind,
        original_name,
        mut stored,
    } = pending;
    let tx = super::transaction::begin(db).await?;
    // 数据库写入开始前启用取消保护：中途取消或结果未知时保留正式文件和恢复标记。
    stored.begin_database_write();
    // 资产与调用方引用必须全部登记成功；保留整体错误，供下方判断回滚是否已确认并处理文件。
    let result: Result<media_asset::Model, MediaError> = async {
        let asset = insert_asset(&tx, id, kind, &original_name, &stored).await?;
        register(&tx, &asset).await?;
        Ok(asset)
    }
    .await;
    let asset = match result {
        Ok(asset) => asset,
        Err(error) => {
            if tx.rollback().await.is_ok() {
                stored.database_failure_is_known();
            }
            return Err(error);
        }
    };
    if let Err(error) = tx.commit().await {
        // 提交可能已在服务端成功，因此保留文件和待登记标记供恢复处理。
        // 此时重新查询未查到记录也不能证明进行中的提交已失败。
        return Err(error.into());
    }
    // 提交成功后先通知再清除标记；任一步失败都返回错误，已登记文件不得删除，遗留标记供恢复处理。
    stored.notify_database_committed()?;
    tokio::task::yield_now().await;
    stored.mark_registered()?;
    Ok(asset)
}

/// 启动时按数据库最终状态处理上传凭证；仅裸临时分片受年龄保护。
pub async fn recover_stale_uploads(
    db: &DatabaseConnection,
    storage: &LocalMediaStorage,
    stale_age: Duration,
) -> Result<(), MediaError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for entry in storage.incoming_entries()? {
        if entry.name.ends_with(".part") {
            let modified = u64::try_from(entry.modified_unix_seconds).unwrap_or(0);
            if now.saturating_sub(modified) < stale_age.as_secs() {
                continue;
            }
            storage.remove_incoming(&entry.name).await?;
            continue;
        }
        if entry.name.ends_with(".pending") {
            let marker = match storage.read_pending_marker(&entry.name) {
                Ok(marker) => marker,
                Err(error) => {
                    eprintln!("retaining invalid media recovery marker: {error}");
                    continue;
                }
            };
            // 在同一变更锁内重读凭证和数据库，使等待恢复期间完成的登记也可见。
            storage
                .recover_pending_upload(db, &entry.name, &marker)
                .await?;
        }
    }
    storage.notify_recovery_cycle_completed()?;
    Ok(())
}

/// 在附件替换请求中准备新文件并提交槽位切换。
pub async fn replace_attachment<S: ChunkSource + Send>(
    db: &DatabaseConnection,
    storage: &LocalMediaStorage,
    target: AttachmentTarget,
    original_name: &str,
    declared_mime: &str,
    policy: &UploadPolicy,
    source: S,
) -> Result<media_asset::Model, MediaError> {
    let session = storage
        .begin_typed_upload(target.kind(), source.declared_byte_size())
        .await?;
    // 内部入口沿用路由的锁序和早期父版本检查，拒绝时源数据还未读取。
    preflight_episode(db, target).await?;
    let pending = prepare_attachment(
        session,
        target,
        original_name,
        declared_mime,
        policy,
        source,
    )
    .await?;
    Ok(commit_attachment(db, pending).await?.asset)
}

/// 在槽位切换前验证版本并流式保存新文件，保留旧引用。
pub(crate) async fn prepare_attachment<S: ChunkSource + Send>(
    session: super::storage::UploadSession<'_>,
    target: AttachmentTarget,
    original_name: &str,
    declared_mime: &str,
    policy: &UploadPolicy,
    source: S,
) -> Result<PendingAttachment, MediaError> {
    if target.expected_version() <= 0 {
        return Err(MediaError::InvalidVersion);
    }
    let id = Uuid::new_v4();
    let storage = session.storage.clone();
    let file = match target {
        AttachmentTarget::EpisodeVideo { .. } | AttachmentTarget::EpisodeSubtitle { .. } => {
            // 只验证私有分片，最终事务核对父子版本前不会创建正式目录或发布恢复凭证。
            AttachmentFile::EpisodePart(
                session
                    .stage_episode(
                        id,
                        target.kind(),
                        original_name,
                        declared_mime,
                        policy,
                        source,
                    )
                    .await?,
            )
        }
        _ => AttachmentFile::Stored(
            session
                .store(
                    id,
                    target.kind(),
                    original_name,
                    declared_mime,
                    policy,
                    source,
                )
                .await?,
        ),
    };
    Ok(PendingAttachment {
        metadata: AttachmentMetadata {
            id,
            target,
            original_name: original_name.to_owned(),
        },
        file,
        storage,
    })
}

/// 在新文件准备后协调锁、事务切换和旧文件清理，区分提交前后失败。
pub(crate) async fn commit_attachment(
    db: &DatabaseConnection,
    pending: PendingAttachment,
) -> Result<CommittedAttachment, MediaError> {
    // 传输结束后才取数据库咨询锁，本地锁继续覆盖文件准备、事务等待和出错清理。
    let tx = super::transaction::begin(db).await?;
    let (mut stored, slot) = match pending.file {
        AttachmentFile::EpisodePart(part) => {
            let slot = match lock_target_episode(&tx, pending.metadata.target).await {
                Ok(slot) => slot,
                Err(error) => {
                    tx.rollback().await?;
                    part.discard()?;
                    return Err(error);
                }
            };
            // 父、季、集行锁持续到提交；只有此时才创建恢复凭证并提升附件。
            match part.promote(&pending.storage) {
                Ok(stored) => (stored, Some(slot)),
                Err(failure) => {
                    // 还未 INSERT。先确认咨询锁与父子行锁已释放，再在本地锁内扫描并清理视频。
                    // 回滚确认丢失或请求取消时由启动恢复处理凭证，此处不能把不明状态报告为 507。
                    tx.rollback()
                        .await
                        .map_err(|_| MediaError::ReplacementFailed)?;
                    return Err(failure.rollback());
                }
            }
        }
        AttachmentFile::Stored(stored) => (stored, None),
    };
    // 先保护正式文件再交接本地锁，交接异常或后续等待被取消时仅留证据，不在事务内扫描文件。
    stored.begin_database_write();
    let guard = stored.take_mutation_guard()?;
    let removal = removal::continue_with_guard(&pending.storage, guard);
    let mut staged = None;
    let result =
        replace_before_commit(&tx, &pending.metadata, &stored, &removal, &mut staged, slot).await;
    let committed = match result {
        Ok(committed) => committed,
        Err(error) => {
            let rolled_back = tx.rollback().await.is_ok();
            if rolled_back {
                stored.database_failure_is_known();
            }
            let restore_result = staged
                .take()
                .map(|staged| staged.restore(&pending.storage))
                .transpose();
            stored.return_mutation_guard(removal.into_guard())?;
            restore_result.map_err(|_| MediaError::ReplacementFailed)?;
            // 只有事务回滚和旧文件恢复均已确认，才把提交前的视频 ENOSPC 报为可重试容量错误。
            if let MediaError::Io(cause) = &error
                && cause.kind() == std::io::ErrorKind::StorageFull
            {
                if rolled_back && pending.metadata.target.kind() == MediaKind::Video {
                    stored.finish_known_rollback()?;
                    return Err(MediaError::StorageSpaceLow {
                        available_bytes: None,
                        required_bytes: (stored.byte_size as u64)
                            .checked_add(super::MEDIA_CAPACITY_RESERVE_BYTES),
                        reserve_bytes: super::MEDIA_CAPACITY_RESERVE_BYTES,
                    });
                }
                return Err(MediaError::ReplacementFailed);
            }
            return Err(error);
        }
    };
    if tx.commit().await.is_err() || stored.replacement_commit_acknowledged().is_err() {
        // COMMIT 可能已生效；旧文件留在删除清单，新文件保留 pending，启动按实际引用裁定。
        return Err(MediaError::ReplacementOutcomeUnknown);
    }
    // 数据库提交后，注册新资产或清理旧隔离副本的失败均映射为 ReplacementFinalizationFailed，与提交前的 ReplacementFailed 区分。
    stored
        .notify_database_committed()
        .map_err(|_| MediaError::ReplacementFinalizationFailed)?;
    tokio::task::yield_now().await;
    stored
        .mark_registered()
        .map_err(|_| MediaError::ReplacementFinalizationFailed)?;
    if let Some(staged) = staged {
        staged
            .finish(&pending.storage)
            .map_err(|_| MediaError::ReplacementFinalizationFailed)?;
    }
    Ok(CommittedAttachment {
        asset: committed.asset,
        version: committed.version,
        series_version: committed.series_version,
    })
}

/// 管理员移除字幕时更新空槽位与版本，按同一恢复协议隔离并同步删除旧资产。
pub(crate) async fn remove_subtitle_attachment(
    db: &DatabaseConnection,
    storage: &LocalMediaStorage,
    target: AttachmentTarget,
) -> Result<SwitchOutcome, MediaError> {
    if target.kind() != MediaKind::Subtitle {
        return Err(MediaError::SubtitleFormatUnsupported);
    }
    if target.expected_version() <= 0 {
        return Err(MediaError::InvalidVersion);
    }
    // 先获取进程内文件锁再开启媒体事务，沿用替换时的全局顺序，避免与删除或恢复互锁。
    let removal = removal::acquire(storage).await?;
    let tx = super::transaction::begin(db).await?;
    let mut staged = None;
    let outcome = match switch_reference(&tx, target, None, &removal, &mut staged, None).await {
        Ok(outcome) => outcome,
        Err(error) => {
            // 尚未提交，清空槽位失败时恢复旧文件；恢复失败保留清单供下次启动处理。
            let _ = tx.rollback().await;
            if let Some(staged) = staged {
                staged
                    .restore(storage)
                    .map_err(|_| MediaError::ReplacementFailed)?;
            }
            return Err(error);
        }
    };
    // 提交失败可能已经落库，此时保留旧文件的隔离清单，由启动恢复用实际引用判断去留。
    tx.commit()
        .await
        .map_err(|_| MediaError::ReplacementOutcomeUnknown)?;
    if let Some(staged) = staged {
        staged
            .finish(storage)
            .map_err(|_| MediaError::ReplacementFinalizationFailed)?;
    }
    Ok(outcome)
}

/// 在附件事务提交前登记新资产、切换引用并暂存旧资产。
async fn replace_before_commit(
    tx: &DatabaseTransaction,
    metadata: &AttachmentMetadata,
    stored: &StoredFile,
    removal: &RemovalSession,
    staged: &mut Option<StagedOperation>,
    slot: Option<LockedEpisodeSlot>,
) -> Result<CommittedAttachment, MediaError> {
    // 新资产登记、归属槽位切换和旧资产记录删除共用一个事务，避免媒体资产被多个槽位同时引用。
    let asset = insert_asset(
        tx,
        metadata.id,
        metadata.target.kind(),
        &metadata.original_name,
        stored,
    )
    .await?;
    let outcome =
        switch_reference(tx, metadata.target, Some(asset.id), removal, staged, slot).await?;
    let committed = CommittedAttachment {
        asset,
        version: outcome.version,
        series_version: outcome.series_version,
    };
    Ok(committed)
}

/// 在媒体登记事务中根据已保存文件创建资产元数据。
async fn insert_asset<C: sea_orm::ConnectionTrait>(
    db: &C,
    id: Uuid,
    kind: MediaKind,
    original_name: &str,
    stored: &StoredFile,
) -> Result<media_asset::Model, MediaError> {
    Ok(media_asset::ActiveModel {
        id: Set(id),
        storage_key: Set(stored.storage_key.clone()),
        original_name: Set(original_name.to_owned()),
        mime_type: Set(stored.mime_type.clone()),
        byte_size: Set(stored.byte_size),
        purpose: Set(kind.purpose().to_owned()),
        checksum_sha256: Set(Some(stored.checksum_sha256.clone())),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// 记录在同一事务中锁定且通过单集版本与草稿检查的目标和父剧。
struct LockedEpisodeSlot {
    parent: series::Model,
    episode: episode::Model,
}

/// 在读取单集附件正文前用短事务预检父子版本，旧视频调用方仍可只在提交时检查单集版本。
pub(crate) async fn preflight_episode(
    db: &DatabaseConnection,
    target: AttachmentTarget,
) -> Result<(), MediaError> {
    if matches!(
        target,
        AttachmentTarget::EpisodeVideo {
            series_version: Some(_),
            ..
        } | AttachmentTarget::EpisodeSubtitle { .. }
    ) {
        let tx = super::transaction::begin(db).await?;
        let check = lock_target_episode(&tx, target).await;
        // 预检不写入，所有结果均在显式回滚释放咨询锁及行锁后返回，慢请求不占用这些锁。
        tx.rollback().await?;
        check?;
    }
    Ok(())
}

/// 单集预检和最终提升均在事务中核对归属及单集版本；有父版本声明时一并核对。
async fn lock_target_episode(
    tx: &DatabaseTransaction,
    target: AttachmentTarget,
) -> Result<LockedEpisodeSlot, MediaError> {
    let (id, version, series_version) = match target {
        AttachmentTarget::EpisodeVideo {
            id,
            version,
            series_version,
        } => (id, version, series_version),
        AttachmentTarget::EpisodeSubtitle {
            id,
            version,
            series_version,
        } => {
            if version <= 0 || series_version <= 0 {
                return Err(MediaError::InvalidVersion);
            }
            (id, version, Some(series_version))
        }
        _ => return Err(MediaError::InvalidVersion),
    };
    let slot = lock_episode_slot(tx, id, version).await?;
    if series_version.is_some_and(|expected| slot.parent.version != expected) {
        return Err(MediaError::VersionConflict);
    }
    Ok(slot)
}

/// 按整剧、季、单集的写锁顺序重新核对归属及单集版本，返回的快照只在当前事务有效。
async fn lock_episode_slot(
    tx: &DatabaseTransaction,
    id: Uuid,
    version: i64,
) -> Result<LockedEpisodeSlot, MediaError> {
    // 先读取不可变祖先，再按全局顺序锁住全部内容记录：series -> season -> episode。
    // 加锁后重新核对每条父子关系，避免并发移动或删除使先前读取的层级失效。
    let episode_hint = episode::Entity::find_by_id(id)
        .one(tx)
        .await?
        .ok_or(MediaError::TargetNotFound)?;
    let season_hint = season::Entity::find_by_id(episode_hint.season_id)
        .one(tx)
        .await?
        .ok_or(MediaError::TargetNotFound)?;
    let parent = series::Entity::find_by_id(season_hint.series_id)
        .lock_exclusive()
        .one(tx)
        .await?
        .ok_or(MediaError::TargetNotFound)?;
    let season = season::Entity::find()
        .filter(season::Column::Id.eq(season_hint.id))
        .filter(season::Column::SeriesId.eq(parent.id))
        .lock_exclusive()
        .one(tx)
        .await?
        .ok_or(MediaError::TargetNotFound)?;
    let model = episode::Entity::find()
        .filter(episode::Column::Id.eq(id))
        .filter(episode::Column::SeasonId.eq(season.id))
        .lock_exclusive()
        .one(tx)
        .await?
        .ok_or(MediaError::TargetNotFound)?;
    if model.status != "draft" {
        return Err(MediaError::ReadOnly);
    }
    if model.version != version {
        return Err(MediaError::VersionConflict);
    }
    Ok(LockedEpisodeSlot {
        parent,
        episode: model,
    })
}

/// 在替换或移除事务中锁定目标，再通过版本校验切换槽位和删除旧资产记录。
async fn switch_reference(
    tx: &DatabaseTransaction,
    target: AttachmentTarget,
    new_id: Option<Uuid>,
    removal: &RemovalSession,
    staged: &mut Option<StagedOperation>,
    checked_slot: Option<LockedEpisodeSlot>,
) -> Result<SwitchOutcome, MediaError> {
    // 每个槽位先锁定其归属对象并重检版本；单集路径额外锁定祖先以维持层级写入顺序。
    match target {
        AttachmentTarget::MoviePoster { id, version }
        | AttachmentTarget::MovieVideo { id, version }
        | AttachmentTarget::MovieSubtitle { id, version } => {
            let model = movie::Entity::find_by_id(id)
                .lock_exclusive()
                .one(tx)
                .await?
                .ok_or(MediaError::TargetNotFound)?;
            if model.status != "draft" {
                return Err(MediaError::ReadOnly);
            }
            if model.version != version {
                return Err(MediaError::VersionConflict);
            }
            let (old, column) = match target.kind() {
                MediaKind::Poster => (model.poster_asset_id, movie::Column::PosterAssetId),
                MediaKind::Video => (model.video_asset_id, movie::Column::VideoAssetId),
                MediaKind::Subtitle => (model.subtitle_asset_id, movie::Column::SubtitleAssetId),
            };
            let old_to_delete = stage_old_asset(tx, removal, staged, old).await?;
            // 电影槽位与旧资产删除共享事务；任一步失败会触发外层回滚并恢复暂存文件。
            let result = movie::Entity::update_many()
                .col_expr(column, Expr::value(new_id))
                .col_expr(movie::Column::Version, Expr::value(version + 1))
                .col_expr(
                    movie::Column::UpdatedAt,
                    Expr::value(chrono::Utc::now().fixed_offset()),
                )
                .filter(movie::Column::Id.eq(model.id))
                .filter(movie::Column::Version.eq(version))
                .exec(tx)
                .await?;
            if result.rows_affected != 1 {
                return Err(MediaError::VersionConflict);
            }
            delete_old_asset(tx, old_to_delete).await?;
            Ok(SwitchOutcome {
                version: version + 1,
                series_version: None,
            })
        }
        AttachmentTarget::SeriesPoster { id, version } => {
            let model = series::Entity::find_by_id(id)
                .lock_exclusive()
                .one(tx)
                .await?
                .ok_or(MediaError::TargetNotFound)?;
            if model.status != "draft" {
                return Err(MediaError::ReadOnly);
            }
            if model.version != version {
                return Err(MediaError::VersionConflict);
            }
            let old = model.poster_asset_id;
            let old_to_delete = stage_old_asset(tx, removal, staged, old).await?;
            // 整剧海报引用、版本和旧资产一起更新；收集失败供外层恢复旧文件，避免半完成替换。
            let database_result: Result<(), MediaError> = async {
                let result = series::Entity::update_many()
                    .col_expr(series::Column::PosterAssetId, Expr::value(new_id))
                    .col_expr(series::Column::Version, Expr::value(version + 1))
                    .col_expr(
                        series::Column::UpdatedAt,
                        Expr::value(chrono::Utc::now().fixed_offset()),
                    )
                    .filter(series::Column::Id.eq(model.id))
                    .filter(series::Column::Version.eq(version))
                    .exec(tx)
                    .await?;
                if result.rows_affected != 1 {
                    return Err(MediaError::VersionConflict);
                }
                delete_old_asset(tx, old_to_delete).await
            }
            .await;
            database_result?;
            Ok(SwitchOutcome {
                version: version + 1,
                series_version: None,
            })
        }
        AttachmentTarget::EpisodeVideo { version, .. }
        | AttachmentTarget::EpisodeSubtitle { version, .. } => {
            let LockedEpisodeSlot {
                parent,
                episode: model,
            } = match checked_slot {
                Some(slot) => slot,
                None => lock_target_episode(tx, target).await?,
            };
            let (old, column) = if target.kind() == MediaKind::Subtitle {
                (model.subtitle_asset_id, episode::Column::SubtitleAssetId)
            } else {
                (model.video_asset_id, episode::Column::VideoAssetId)
            };
            let old_to_delete = stage_old_asset(tx, removal, staged, old).await?;
            // 单集媒体更改同时推进单集与整剧版本；任一写入失败均返回外层恢复暂存状态。
            let database_result: Result<(), MediaError> = async {
                let episode_result = episode::Entity::update_many()
                    .col_expr(column, Expr::value(new_id))
                    .col_expr(episode::Column::Version, Expr::value(version + 1))
                    .col_expr(
                        episode::Column::UpdatedAt,
                        Expr::value(chrono::Utc::now().fixed_offset()),
                    )
                    .filter(episode::Column::Id.eq(model.id))
                    .filter(episode::Column::Version.eq(version))
                    .exec(tx)
                    .await?;
                if episode_result.rows_affected != 1 {
                    return Err(MediaError::VersionConflict);
                }
                let parent_result = series::Entity::update_many()
                    .col_expr(series::Column::Version, Expr::value(parent.version + 1))
                    .col_expr(
                        series::Column::UpdatedAt,
                        Expr::value(chrono::Utc::now().fixed_offset()),
                    )
                    .filter(series::Column::Id.eq(parent.id))
                    .filter(series::Column::Version.eq(parent.version))
                    .exec(tx)
                    .await?;
                if parent_result.rows_affected != 1 {
                    return Err(MediaError::VersionConflict);
                }
                delete_old_asset(tx, old_to_delete).await
            }
            .await;
            database_result?;
            Ok(SwitchOutcome {
                version: version + 1,
                series_version: Some(parent.version + 1),
            })
        }
    }
}

/// 在切换媒体引用前隔离旧文件，使事务失败时能够恢复。
async fn stage_old_asset(
    tx: &DatabaseTransaction,
    removal: &RemovalSession,
    staged: &mut Option<StagedOperation>,
    old_id: Option<Uuid>,
) -> Result<Option<Uuid>, MediaError> {
    let Some(old_id) = old_id else {
        return Ok(None);
    };
    let old = media_asset::Entity::find_by_id(old_id)
        .one(tx)
        .await?
        .ok_or(MediaError::TargetNotFound)?;
    // 数据库引用切换前先将旧文件隔离；事务未提交时可恢复，提交后才允许同步删除。
    *staged = Some(
        removal
            .stage_retaining(
                "replace-media",
                &[OwnedMedia {
                    asset_id: old.id,
                    storage_key: old.storage_key,
                }],
            )
            .map_err(|error| match error {
                MediaError::Io(ref cause) if cause.kind() == std::io::ErrorKind::StorageFull => {
                    error
                }
                _ => MediaError::ReplacementFailed,
            })?,
    );
    Ok(Some(old_id))
}

/// 在旧文件隔离且引用已切换后删除旧资产记录。
async fn delete_old_asset(
    tx: &DatabaseTransaction,
    old_id: Option<Uuid>,
) -> Result<(), MediaError> {
    let Some(old_id) = old_id else {
        return Ok(());
    };
    // 旧文件已隔离且槽位变更已写入同一事务后，才删除旧资产记录以保持全局槽位独占。
    let deleted = media_asset::Entity::delete_by_id(old_id).exec(tx).await?;
    if deleted.rows_affected != 1 {
        return Err(MediaError::ReplacementFailed);
    }
    Ok(())
}
