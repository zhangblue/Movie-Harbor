use super::{
    AttachmentTarget, LocalMediaStorage, MediaError, MediaKind, UploadCapacityRequirement,
    UploadPolicy,
    upload::{SwitchOutcome, remove_subtitle_attachment},
    validation::MAX_SUBTITLE_BYTES,
};
use crate::{
    auth::{self, AuthState},
    entities::media_asset,
    route_params::parse_uuid,
    series::dto::EpisodeVersionRequest,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, Request, State},
    http::HeaderMap,
    middleware,
    routing::{get, post},
};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};

#[derive(Clone)]
/// 媒体路由共享状态，供上传处理器访问数据库、存储和策略。
struct MediaState {
    db: DatabaseConnection,
    storage: LocalMediaStorage,
    policy: UploadPolicy,
}

#[derive(Serialize)]
/// 媒体上传响应，供客户端取得资产及更新后的版本。
struct MediaAssetResponse {
    id: String,
    original_name: String,
    mime_type: String,
    byte_size: i64,
    version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    series_version: Option<i64>,
}

#[derive(Deserialize)]
/// 媒体上传查询参数，供路由读取目标内容的预期版本。
struct VersionQuery {
    version: i64,
}

/// 单集字幕写入要求同时提供单集和父剧版本。
#[derive(Deserialize)]
struct EpisodeSubtitleVersionQuery {
    version: i64,
    series_version: i64,
}

impl MediaAssetResponse {
    /// 在媒体上传完成后将资产及版本整理为接口响应。
    fn new(asset: media_asset::Model, version: i64, series_version: Option<i64>) -> Self {
        Self {
            id: asset.id.to_string(),
            original_name: asset.original_name,
            mime_type: asset.mime_type,
            byte_size: asset.byte_size,
            version,
            series_version,
        }
    }
}

const MULTIPART_OVERHEAD_BYTES: usize = 64 * 1024;
const MAX_FILE_NAME_BYTES: usize = 255;

/// 在组装应用路由时注册供代理调用的媒体授权接口。
pub fn authorization_router(state: AuthState) -> Router {
    Router::new()
        .route("/api/media/authorize", get(super::authorization::authorize))
        .with_state(state)
}

/// 在组装应用路由时注册当前领域的接口及共享状态。
pub fn router(
    auth_state: AuthState,
    storage: LocalMediaStorage,
    policy: UploadPolicy,
) -> Result<Router, MediaError> {
    // Axum 在此路由最多接收策略文件上限加 64 KiB Multipart 开销；流式存储仍按策略上限校验文件本身。
    let body_limit = usize::try_from(policy.max_bytes())
        .ok()
        .and_then(|limit| limit.checked_add(MULTIPART_OVERHEAD_BYTES))
        .ok_or(MediaError::TooLarge)?;
    let state = MediaState {
        db: auth_state.db.clone(),
        storage,
        policy,
    };
    Ok(Router::new()
        .route("/api/admin/media/posters/stage", post(stage_poster))
        .route("/api/admin/media/movies/{id}/poster", post(movie_poster))
        .route("/api/admin/media/movies/{id}/video", post(movie_video))
        .route("/api/admin/media/series/{id}/poster", post(series_poster))
        .route("/api/admin/media/episodes/{id}/video", post(episode_video))
        .route_layer(DefaultBodyLimit::max(body_limit))
        // 字幕与视频配置独立，限制整个表单，同时由存储层按文件字节数精确校验。
        .route(
            "/api/admin/media/movies/{id}/subtitle",
            post(movie_subtitle)
                .delete(delete_movie_subtitle)
                .layer(DefaultBodyLimit::max(
                    MAX_SUBTITLE_BYTES as usize + MULTIPART_OVERHEAD_BYTES,
                )),
        )
        .route(
            "/api/admin/media/episodes/{id}/subtitle",
            post(episode_subtitle)
                .delete(delete_episode_subtitle)
                .layer(DefaultBodyLimit::max(
                    MAX_SUBTITLE_BYTES as usize + MULTIPART_OVERHEAD_BYTES,
                )),
        )
        .route_layer(middleware::from_fn_with_state(
            auth_state,
            auth::routes::require_session,
        ))
        .with_state(state))
}

/// 视频路由唯一接受的文件字节声明头，值不含 multipart 封装开销。
const MEDIA_BYTE_SIZE_HEADER: &str = "X-Media-Byte-Size";

/// 在任何视频字段读取前解析唯一、无符号且不含前导零的十进制声明值。
fn video_capacity(headers: &HeaderMap) -> Result<UploadCapacityRequirement, MediaError> {
    let mut values = headers.get_all(MEDIA_BYTE_SIZE_HEADER).iter();
    let text = values
        .next()
        .and_then(|value| value.to_str().ok())
        .ok_or(MediaError::DeclaredSizeInvalid)?;
    if values.next().is_some()
        || text.is_empty()
        || (text.len() > 1 && text.starts_with('0'))
        || !text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(MediaError::DeclaredSizeInvalid);
    }
    Ok(UploadCapacityRequirement::video(
        text.parse().map_err(|_| MediaError::DeclaredSizeInvalid)?,
    ))
}

/// 在电影海报上传请求中选择对应媒体槽位并执行上传。
async fn movie_poster(
    State(state): State<MediaState>,
    Path(id): Path<String>,
    Query(version): Query<VersionQuery>,
    multipart: Multipart,
) -> Result<Json<MediaAssetResponse>, MediaError> {
    upload(
        state,
        AttachmentTarget::MoviePoster {
            id: parse_uuid(id, MediaError::TargetNotFound)?,
            version: version.version,
        },
        None,
        multipart,
    )
    .await
}

/// 在电影视频上传请求中选择对应媒体槽位并执行上传。
async fn movie_video(
    State(state): State<MediaState>,
    Path(id): Path<String>,
    Query(version): Query<VersionQuery>,
    request: Request,
) -> Result<Json<MediaAssetResponse>, MediaError> {
    upload_video(
        state,
        AttachmentTarget::MovieVideo {
            id: parse_uuid(id, MediaError::TargetNotFound)?,
            version: version.version,
        },
        request,
    )
    .await
}

/// 在剧集海报上传请求中选择对应媒体槽位并执行上传。
async fn series_poster(
    State(state): State<MediaState>,
    Path(id): Path<String>,
    Query(version): Query<VersionQuery>,
    multipart: Multipart,
) -> Result<Json<MediaAssetResponse>, MediaError> {
    upload(
        state,
        AttachmentTarget::SeriesPoster {
            id: parse_uuid(id, MediaError::TargetNotFound)?,
            version: version.version,
        },
        None,
        multipart,
    )
    .await
}

/// 在单集视频上传请求中选择对应媒体槽位并执行上传。
async fn episode_video(
    State(state): State<MediaState>,
    Path(id): Path<String>,
    Query(version): Query<EpisodeVersionRequest>,
    request: Request,
) -> Result<Json<MediaAssetResponse>, MediaError> {
    upload_video(
        state,
        AttachmentTarget::EpisodeVideo {
            id: parse_uuid(id, MediaError::TargetNotFound)?,
            version: version.version,
            series_version: version.series_version,
        },
        request,
    )
    .await
}

/// 上传电影字幕时将表单交给电影草稿的版本化附件流程。
async fn movie_subtitle(
    State(state): State<MediaState>,
    Path(id): Path<String>,
    Query(version): Query<VersionQuery>,
    multipart: Multipart,
) -> Result<Json<MediaAssetResponse>, MediaError> {
    let target = AttachmentTarget::MovieSubtitle {
        id: parse_uuid(id, MediaError::TargetNotFound)?,
        version: version.version,
    };
    upload(state, target, None, multipart).await
}

/// 移除电影字幕时清空草稿槽位，并返回同步清理后的电影版本。
async fn delete_movie_subtitle(
    State(state): State<MediaState>,
    Path(id): Path<String>,
    Query(version): Query<VersionQuery>,
) -> Result<Json<SwitchOutcome>, MediaError> {
    let target = AttachmentTarget::MovieSubtitle {
        id: parse_uuid(id, MediaError::TargetNotFound)?,
        version: version.version,
    };
    Ok(Json(
        remove_subtitle_attachment(&state.db, &state.storage, target).await?,
    ))
}

/// 上传单集字幕时在父子版本一致后将文件绑定到单集草稿。
async fn episode_subtitle(
    State(state): State<MediaState>,
    Path(id): Path<String>,
    Query(version): Query<EpisodeSubtitleVersionQuery>,
    multipart: Multipart,
) -> Result<Json<MediaAssetResponse>, MediaError> {
    upload(
        state,
        episode_subtitle_target(id, version)?,
        None,
        multipart,
    )
    .await
}

/// 移除单集字幕时锁定原层级，清理完成后返回父子新版本。
async fn delete_episode_subtitle(
    State(state): State<MediaState>,
    Path(id): Path<String>,
    Query(version): Query<EpisodeSubtitleVersionQuery>,
) -> Result<Json<SwitchOutcome>, MediaError> {
    let target = episode_subtitle_target(id, version)?;
    Ok(Json(
        remove_subtitle_attachment(&state.db, &state.storage, target).await?,
    ))
}

/// 在单集字幕写入路由中将必需的版本和受控单集标识传给媒体事务。
fn episode_subtitle_target(
    id: String,
    version: EpisodeSubtitleVersionQuery,
) -> Result<AttachmentTarget, MediaError> {
    Ok(AttachmentTarget::EpisodeSubtitle {
        id: parse_uuid(id, MediaError::TargetNotFound)?,
        version: version.version,
        series_version: version.series_version,
    })
}

/// 视频请求先解析声明并限定原始流，容量不足时仍在任何帧读取之前返回。
async fn upload_video(
    state: MediaState,
    target: AttachmentTarget,
    request: Request,
) -> Result<Json<MediaAssetResponse>, MediaError> {
    let capacity = video_capacity(request.headers())?;
    let (request, progress) = super::video_body::guard(
        request,
        capacity.declared_bytes,
        MULTIPART_OVERHEAD_BYTES as u64,
    );
    let multipart = Multipart::from_request(request, &())
        .await
        .map_err(|_| MediaError::Multipart("invalid multipart boundary".into()))?;
    upload(state, target, Some((capacity, &progress)), multipart)
        .await
        .map_err(|err| progress.classify(err))
}

/// 在媒体上传请求中解析表单并协调文件准备和槽位切换。
async fn upload(
    state: MediaState,
    target: AttachmentTarget,
    requirement: Option<(UploadCapacityRequirement, &super::video_body::Progress)>,
    mut multipart: Multipart,
) -> Result<Json<MediaAssetResponse>, MediaError> {
    // 视频必须先在锁内复核容量，避免 next_field 为解析首字段而预读视频正文。
    let video_session = match requirement {
        Some((capacity, _)) => Some(state.storage.begin_upload(Some(capacity)).await?),
        None => None,
    };
    // 在读取首个字段前拒绝过期的单集父子版本，随后释放数据库锁供其他内容事务使用。
    super::upload::preflight_episode(&state.db, target).await?;
    // 仅接收一个名为 file 的字段；文件名限制为 255 字节，声明 MIME 由上传策略进一步校验。
    let field = multipart
        .next_field()
        .await
        .map_err(map_multipart_error)?
        .ok_or(MediaError::InvalidFileName)?;
    if let Some((_, progress)) = requirement {
        progress.field_ready();
    }
    if field.name() != Some("file") {
        return Err(MediaError::InvalidFileName);
    }
    let original_name = field
        .file_name()
        .ok_or(MediaError::InvalidFileName)?
        .to_owned();
    if original_name.len() > MAX_FILE_NAME_BYTES {
        return Err(MediaError::InvalidFileName);
    }
    let declared_mime = field
        .content_type()
        .or((target.kind() == MediaKind::Subtitle).then_some("application/octet-stream"))
        .ok_or(MediaError::UnsupportedType)?
        .to_owned();
    // 海报和字幕解析元数据后取得锁，视频继续持有复核容量时取得的同一把锁。
    let session = match video_session {
        Some(session) => session,
        None => state.storage.begin_upload(None).await?,
    };
    let pending = super::upload::prepare_attachment(
        session,
        target,
        &original_name,
        &declared_mime,
        &state.policy,
        field,
    )
    .await?;
    // 已暂存的首个文件必须没有同请求的额外字段，避免默默忽略未被处理的 Multipart 内容。
    if multipart
        .next_field()
        .await
        .map_err(map_multipart_error)?
        .is_some()
    {
        return Err(MediaError::Multipart(
            "exactly one file field is required".into(),
        ));
    }
    let committed = super::upload::commit_attachment(&state.db, pending).await?;
    Ok(Json(MediaAssetResponse::new(
        committed.asset,
        committed.version,
        committed.series_version,
    )))
}

/// 在解析上传表单失败时转换为媒体领域错误。
fn map_multipart_error(error: axum::extract::multipart::MultipartError) -> MediaError {
    // 仅将提取器的请求体上限错误映射为稳定的 TooLarge，其余格式错误保留为 Multipart。
    if error.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
        MediaError::TooLarge
    } else {
        MediaError::Multipart(error.to_string())
    }
}

/// 在暂存海报请求中解析上传内容并返回可消费的令牌。
async fn stage_poster(
    State(state): State<MediaState>,
    Extension(principal): Extension<auth::mcp::ManagementPrincipal>,
    mut multipart: Multipart,
) -> Result<axum::response::Response, super::staged_poster::StagedPosterError> {
    use axum::response::IntoResponse;
    let auth::mcp::ManagementPrincipal::Mcp { key_digest } = principal else {
        return Ok(axum::http::StatusCode::FORBIDDEN.into_response());
    };
    let field = multipart
        .next_field()
        .await
        .map_err(map_multipart_error)?
        .ok_or(MediaError::InvalidFileName)?;
    if field.name() != Some("file") {
        return Err(MediaError::InvalidFileName.into());
    }
    let original_name = field
        .file_name()
        .ok_or(MediaError::InvalidFileName)?
        .to_owned();
    if original_name.len() > MAX_FILE_NAME_BYTES {
        return Err(MediaError::InvalidFileName.into());
    }
    let declared_mime = field
        .content_type()
        .ok_or_else(|| MediaError::Multipart("file content-type is required".into()))?
        .to_owned();
    super::staged_poster::cleanup_expired(
        &state.db,
        &state.storage,
        chrono::Utc::now().fixed_offset(),
        super::staged_poster::STAGE_CLEANUP_LIMIT,
    )
    .await?;
    let pending = super::upload::prepare_new_asset(
        &state.storage,
        super::MediaKind::Poster,
        &original_name,
        &declared_mime,
        &state.policy,
        field,
    )
    .await?;
    // Dropping the prepared file on malformed or additional fields uses existing identity-bound cleanup.
    if multipart
        .next_field()
        .await
        .map_err(map_multipart_error)?
        .is_some()
    {
        return Err(MediaError::Multipart("exactly one file field is required".into()).into());
    }
    let response = super::staged_poster::stage_prepared(&state.db, &key_digest, pending).await?;
    Ok((
        axum::http::StatusCode::CREATED,
        [("cache-control", "no-store")],
        Json(response),
    )
        .into_response())
}
