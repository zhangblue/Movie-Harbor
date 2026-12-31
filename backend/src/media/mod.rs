mod authorization;
pub(crate) mod hls;
pub(crate) mod path;
pub mod removal;
pub mod routes;
pub mod staged_poster;
pub mod storage;
pub(crate) mod transaction;
pub mod upload;
pub mod validation;
mod video_body;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use std::{fmt, io};

pub(crate) use authorization::{join_media_asset_ownership, owned_slot_condition};

pub use storage::{
    ChunkSource, LocalMediaStorage, StorageCapacity, StorageCapacityReader, StorageEvent,
    StorageHooks, StoredFile,
};
/// 系统概览和视频上传共用的媒体卷安全保留字节数。
pub const MEDIA_CAPACITY_RESERVE_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// 在 API 路由可用前恢复持久化操作并探测媒体卷，满卷时先用预留位置回收未登记视频。
pub async fn prepare_for_serving(
    db: &sea_orm::DatabaseConnection,
    storage: &LocalMediaStorage,
) -> Result<(), Box<dyn std::error::Error>> {
    // 先按删除清单恢复已登记正式文件，随后处理上传凭证和过期海报。
    removal::recover(db, storage).await?;
    upload::recover_stale_uploads(db, storage, std::time::Duration::from_secs(3600)).await?;
    staged_poster::cleanup_expired(
        db,
        storage,
        chrono::Utc::now().fixed_offset(),
        staged_poster::STARTUP_CLEANUP_LIMIT,
    )
    .await?;
    // 恢复完成后再为探测分配新的目录项，失败仍阻止服务进入监听状态。
    storage.verify_hard_links()?;
    hls::recover_workspace(storage).await?;
    Ok(())
}

/// 视频上传取得变更锁后用于容量复核与流式计数的声明。
#[derive(Clone, Copy, Debug)]
pub(crate) struct UploadCapacityRequirement {
    declared_bytes: u64,
    reserve_bytes: u64,
}

impl UploadCapacityRequirement {
    /// 视频声明完成后统一附加固定保留量，所有调用方共用相同门槛。
    fn video(declared_bytes: u64) -> Self {
        Self {
            declared_bytes,
            reserve_bytes: MEDIA_CAPACITY_RESERVE_BYTES,
        }
    }
}

pub use upload::{AttachmentTarget, replace_attachment, store_new_asset};
pub use validation::{MediaKind, UploadPolicy};

/// 在发布边界同时检查已登记资产的用途、声明类型和受控键对应的可访问普通文件，拒绝符号链接和非普通文件。
/// 在内容发布校验时检查媒体资产的用途和必要元数据。
pub fn is_publishable_asset<S: AsRef<str>>(
    storage: &LocalMediaStorage,
    asset: Option<&crate::entities::media_asset::Model>,
    purpose: &str,
    allowed_mime_types: &[S],
) -> bool {
    let Some(asset) = asset else {
        return false;
    };
    asset.purpose == purpose
        && allowed_mime_types
            .iter()
            .any(|mime| mime.as_ref() == asset.mime_type)
        && storage
            .is_accessible_regular_file(&asset.storage_key)
            .unwrap_or(false)
}

#[derive(Debug)]
/// 媒体领域错误，供上传、授权和清理流程向调用方报告失败。
pub enum MediaError {
    InvalidFileName,
    InvalidStorageKey,
    UnsupportedType,
    /// 字幕扩展名或声明类型不支持，拒绝继续读取文件。
    SubtitleFormatUnsupported,
    ContentMismatch,
    /// 字幕内容无法通过 UTF-8 或格式校验，保留现有绑定。
    InvalidSubtitleContent,
    TooLarge,
    StorageCapacityUnavailable,
    StorageSpaceLow {
        available_bytes: Option<u64>,
        required_bytes: Option<u64>,
        reserve_bytes: u64,
    },
    DeclaredSizeInvalid,
    DeclaredSizeMismatch,
    UploadIdle,
    Empty,
    TargetNotFound,
    ReadOnly,
    InvalidVersion,
    VersionConflict,
    StillReferenced,
    ReplacementFailed,
    /// COMMIT 结果未知时通过稳定响应提示客户端重新读取已保存的槽位。
    ReplacementOutcomeUnknown,
    ReplacementFinalizationFailed,
    /// 启动探测无法安全创建、核对或同步清理同卷硬链接。
    StorageCapability {
        requirement: &'static str,
        cause: io::Error,
    },
    Io(io::Error),
    Database(sea_orm::DbErr),
    Multipart(String),
}

impl fmt::Display for MediaError {
    /// 在格式化错误信息时输出对应的可读描述。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidFileName => "invalid upload filename",
            Self::InvalidStorageKey => "invalid media storage key",
            Self::UnsupportedType => "unsupported media type",
            Self::SubtitleFormatUnsupported => {
                "请选择 WebVTT（.vtt）、SSA（.ssa）或 ASS（.ass）字幕文件。"
            }
            Self::ContentMismatch => "media content does not match its declared type",
            Self::InvalidSubtitleContent => {
                "字幕必须是 UTF-8 编码的 WebVTT、SSA 或 ASS 文件，并包含有效的字幕时间。"
            }
            Self::TooLarge => "upload exceeds configured byte limit",
            Self::StorageCapacityUnavailable => "media storage capacity unavailable",
            Self::StorageSpaceLow { .. } => "insufficient media storage space",
            Self::DeclaredSizeInvalid => "invalid declared video size",
            Self::DeclaredSizeMismatch => "video size differs from declared size",
            Self::UploadIdle => "video upload timed out",
            Self::Empty => "upload is empty",
            Self::TargetNotFound => "media attachment target not found",
            Self::ReadOnly => "only draft content can replace media",
            Self::InvalidVersion => "invalid content version",
            Self::VersionConflict => "content version conflict",
            Self::StillReferenced => "media asset is still referenced",
            Self::ReplacementFailed => "media replacement failed",
            Self::ReplacementOutcomeUnknown => "media replacement result unknown",
            Self::ReplacementFinalizationFailed => "media replacement finalization failed",
            Self::StorageCapability { requirement, .. } => requirement,
            Self::Io(_) => "media filesystem operation failed",
            Self::Database(_) => "media database operation failed",
            Self::Multipart(_) => "invalid multipart upload",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for MediaError {
    /// 在检查错误链时返回底层错误。
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(cause) | Self::StorageCapability { cause, .. } => Some(cause),
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for MediaError {
    /// 在文件操作失败时将 I/O 错误包装为媒体错误。
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<sea_orm::DbErr> for MediaError {
    /// 在媒体数据库操作失败时将数据库错误包装为媒体错误。
    fn from(error: sea_orm::DbErr) -> Self {
        Self::Database(error)
    }
}

impl IntoResponse for MediaError {
    /// 在路由返回错误时转换为对应的 HTTP 响应。
    fn into_response(self) -> Response {
        let status = match self {
            Self::DeclaredSizeInvalid
            | Self::DeclaredSizeMismatch
            | Self::InvalidFileName
            | Self::InvalidVersion
            | Self::Empty
            | Self::Multipart(_) => StatusCode::BAD_REQUEST,
            Self::StorageCapacityUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::UploadIdle => StatusCode::REQUEST_TIMEOUT,
            Self::StorageSpaceLow { .. } => StatusCode::INSUFFICIENT_STORAGE,
            Self::UnsupportedType
            | Self::SubtitleFormatUnsupported
            | Self::ContentMismatch
            | Self::InvalidSubtitleContent => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::TargetNotFound => StatusCode::NOT_FOUND,
            Self::ReadOnly | Self::VersionConflict | Self::StillReferenced => StatusCode::CONFLICT,
            Self::InvalidStorageKey
            | Self::ReplacementFailed
            | Self::ReplacementOutcomeUnknown
            | Self::ReplacementFinalizationFailed
            | Self::StorageCapability { .. }
            | Self::Io(_)
            | Self::Database(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        // 只公开固定消息和机器码；采样或文件系统错误中的服务器路径不得进入响应。
        let mut body = serde_json::json!({"error": self.to_string()});
        let code = match self {
            Self::ContentMismatch | Self::InvalidSubtitleContent => "media_content_mismatch",
            Self::SubtitleFormatUnsupported => "subtitle_format_unsupported",
            Self::ReplacementFailed => "media_replace_failed",
            Self::ReplacementOutcomeUnknown => "media_replace_outcome_unknown",
            Self::ReplacementFinalizationFailed => "media_replace_finalization_failed",
            Self::StorageCapacityUnavailable => "storage_capacity_unavailable",
            Self::StorageSpaceLow {
                available_bytes,
                required_bytes,
                reserve_bytes,
            } => {
                body["available_bytes"] = available_bytes.into();
                body["required_bytes"] = required_bytes.into();
                body["reserve_bytes"] = reserve_bytes.into();
                "storage_space_low"
            }
            Self::DeclaredSizeInvalid => "declared_size_invalid",
            Self::DeclaredSizeMismatch => "declared_size_mismatch",
            _ => return (status, Json(body)).into_response(),
        };
        body["code"] = code.into();
        (status, Json(body)).into_response()
    }
}
