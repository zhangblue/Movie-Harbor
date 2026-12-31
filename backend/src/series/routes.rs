use crate::{
    auth::{self, AuthState, mcp::ManagementPrincipal},
    content::Patch,
    media::LocalMediaStorage,
    movies::dto::{DeleteImpactResponse, DeleteResultResponse},
    route_params::parse_uuid,
};
use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    middleware,
    routing::{get, patch, post, put},
};
use sea_orm::DatabaseConnection;

use super::{
    dto::{
        ChildDeleteImpactResponse, CreateEpisodeRequest, CreateSeasonRequest, CreateSeriesRequest,
        EpisodeEnvelope, EpisodeVersionRequest, PrivacyRequest, SeriesListQuery, SeriesResponse,
        SetSeasonNameRequest, UpdateEpisodeRequest, UpdateSeasonRequest, UpdateSeriesRequest,
        VersionRequest,
    },
    service::{
        self, CreateEpisodeCommand, CreateSeasonCommand, DeleteEpisodeCommand, DeleteSeasonCommand,
        SeriesError, TransitionEpisodeCommand, UpdateEpisodeCommand, UpdateSeasonCommand,
    },
};

#[derive(Clone)]
/// 剧集路由共享状态，供请求处理器访问数据库和媒体存储。
struct SeriesState {
    db: DatabaseConnection,
    storage: LocalMediaStorage,
    allowed_video_mime_types: Vec<String>,
}

/// 在组装应用路由时注册当前领域的接口及共享状态。
pub fn router(
    auth_state: AuthState,
    storage: LocalMediaStorage,
    allowed_video_mime_types: Vec<String>,
) -> Router {
    let state = SeriesState {
        db: auth_state.db.clone(),
        storage,
        allowed_video_mime_types,
    };
    Router::new()
        .route("/api/admin/series", get(list).post(create))
        .route("/api/admin/series/{series_id}/privacy", put(set_privacy))
        .route(
            "/api/admin/series/{series_id}",
            get(detail).patch(update).delete(delete_series),
        )
        .route(
            "/api/admin/series/{series_id}/delete-impact",
            get(delete_impact),
        )
        .route(
            "/api/admin/series/{series_id}/publish",
            post(publish_series),
        )
        .route(
            "/api/admin/series/{series_id}/archive",
            post(archive_series),
        )
        .route("/api/admin/series/{series_id}/draft", post(draft_series))
        .route("/api/admin/series/{series_id}/seasons", post(create_season))
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}",
            patch(update_season).delete(delete_season),
        )
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}/name",
            patch(set_season_name),
        )
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}/delete-impact",
            get(season_delete_impact),
        )
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}/episodes",
            post(create_episode),
        )
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}",
            get(episode_detail)
                .patch(update_episode)
                .delete(delete_episode),
        )
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/delete-impact",
            get(episode_delete_impact),
        )
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/publish",
            post(publish_episode),
        )
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/archive",
            post(archive_episode),
        )
        .route(
            "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/draft",
            post(draft_episode),
        )
        .route_layer(middleware::from_fn_with_state(
            auth_state,
            auth::routes::require_session,
        ))
        .with_state(state)
}

/// 在列表请求中读取符合筛选条件的内容并组装响应。
async fn list(
    State(state): State<SeriesState>,
    Query(query): Query<SeriesListQuery>,
) -> Result<Json<Vec<SeriesResponse>>, SeriesError> {
    Ok(Json(service::list(&state.db, query).await?))
}
/// 在创建请求中建立初始内容并返回响应。
async fn create(
    State(state): State<SeriesState>,
    Extension(principal): Extension<ManagementPrincipal>,
    Json(input): Json<CreateSeriesRequest>,
) -> Result<(StatusCode, Json<SeriesResponse>), SeriesError> {
    Ok((
        StatusCode::CREATED,
        Json(match principal {
            ManagementPrincipal::Admin(_) => {
                service::create(&state.db, input.name, input.is_private, input.screen_info).await?
            }
            ManagementPrincipal::Mcp { key_digest } => {
                service::create_mcp(&state.db, input, &key_digest).await?
            }
        }),
    ))
}

/// 在访问范围变更请求中按版本修改隐私设置并返回更新结果。
async fn set_privacy(
    State(state): State<SeriesState>,
    Path(id): Path<String>,
    Json(input): Json<PrivacyRequest>,
) -> Result<Json<SeriesResponse>, SeriesError> {
    Ok(Json(
        service::set_privacy(
            &state.db,
            parse_uuid(id, SeriesError::Invalid)?,
            input.version,
            input.is_private,
        )
        .await?,
    ))
}

/// 在详情请求中读取指定内容并组装关联数据。
async fn detail(
    State(state): State<SeriesState>,
    Path(series_id): Path<String>,
) -> Result<Json<SeriesResponse>, SeriesError> {
    Ok(Json(
        service::detail(&state.db, parse_uuid(series_id, SeriesError::Invalid)?).await?,
    ))
}

/// 在编辑请求中校验状态和版本后保存内容。
async fn update(
    State(state): State<SeriesState>,
    Path(series_id): Path<String>,
    Json(input): Json<UpdateSeriesRequest>,
) -> Result<Json<SeriesResponse>, SeriesError> {
    Ok(Json(
        service::update(
            &state.db,
            parse_uuid(series_id, SeriesError::Invalid)?,
            input,
        )
        .await?,
    ))
}

/// 在创建季请求中校验父剧集和版本并建立季。
async fn create_season(
    State(state): State<SeriesState>,
    Path(series_id): Path<String>,
    Extension(principal): Extension<ManagementPrincipal>,
    Json(input): Json<CreateSeasonRequest>,
) -> Result<(StatusCode, Json<SeriesResponse>), SeriesError> {
    let command = CreateSeasonCommand {
        series_id: parse_uuid(series_id, SeriesError::Invalid)?,
        expected_series_version: input.version,
        number: input.number,
        name: input.name,
    };
    let response = match principal {
        ManagementPrincipal::Admin(_) => service::create_season(&state.db, command).await?,
        ManagementPrincipal::Mcp { .. } => service::create_season_mcp(&state.db, command).await?,
    };
    Ok((StatusCode::CREATED, Json(response)))
}

/// 在修改季请求中检查父剧集版本及已发布单集约束后更新。
async fn update_season(
    State(state): State<SeriesState>,
    Path((series_id, season_id)): Path<(String, String)>,
    Json(input): Json<UpdateSeasonRequest>,
) -> Result<Json<SeriesResponse>, SeriesError> {
    Ok(Json(
        service::update_season(
            &state.db,
            UpdateSeasonCommand {
                series_id: parse_uuid(series_id, SeriesError::Invalid)?,
                season_id: parse_uuid(season_id, SeriesError::Invalid)?,
                expected_series_version: input.version,
                number: Some(input.number),
                name: input.name,
            },
        )
        .await?,
    ))
}

/// 使用季名称专用路由修改或清空名称，供 MCP 在原有并发规则下维护剧集。
async fn set_season_name(
    State(state): State<SeriesState>,
    Path((series_id, season_id)): Path<(String, String)>,
    Json(input): Json<SetSeasonNameRequest>,
) -> Result<Json<SeriesResponse>, SeriesError> {
    if matches!(input.name, Patch::Missing) {
        return Err(SeriesError::Validation(vec!["name"]));
    }
    // 名称路由不提交季号，后续在事务内核对层级和版本并保留当前季号。
    let response = service::update_season(
        &state.db,
        UpdateSeasonCommand {
            series_id: parse_uuid(series_id, SeriesError::Invalid)?,
            season_id: parse_uuid(season_id, SeriesError::Invalid)?,
            expected_series_version: input.version,
            number: None,
            name: input.name,
        },
    )
    .await?;
    Ok(Json(response))
}

/// 在删除季请求中检查层级与状态并同步清理其媒体。
async fn delete_season(
    State(state): State<SeriesState>,
    Path((series_id, season_id)): Path<(String, String)>,
    Json(input): Json<VersionRequest>,
) -> Result<Json<DeleteResultResponse>, SeriesError> {
    Ok(Json(
        service::delete_season(
            &state.db,
            &state.storage,
            DeleteSeasonCommand {
                series_id: parse_uuid(series_id, SeriesError::Invalid)?,
                season_id: parse_uuid(season_id, SeriesError::Invalid)?,
                expected_series_version: input.version,
            },
        )
        .await?,
    ))
}

/// 在删除季前统计其单集与媒体影响。
async fn season_delete_impact(
    State(state): State<SeriesState>,
    Path((series_id, season_id)): Path<(String, String)>,
) -> Result<Json<ChildDeleteImpactResponse>, SeriesError> {
    Ok(Json(
        service::season_delete_impact(
            &state.db,
            parse_uuid(series_id, SeriesError::Invalid)?,
            parse_uuid(season_id, SeriesError::Invalid)?,
        )
        .await?,
    ))
}

/// 在创建单集请求中校验层级和版本后建立草稿。
async fn create_episode(
    State(state): State<SeriesState>,
    Path((series_id, season_id)): Path<(String, String)>,
    Extension(principal): Extension<ManagementPrincipal>,
    Json(input): Json<CreateEpisodeRequest>,
) -> Result<(StatusCode, Json<SeriesResponse>), SeriesError> {
    let command = CreateEpisodeCommand {
        series_id: parse_uuid(series_id, SeriesError::Invalid)?,
        season_id: parse_uuid(season_id, SeriesError::Invalid)?,
        input,
    };
    let response = match principal {
        ManagementPrincipal::Admin(_) => service::create_episode(&state.db, command).await?,
        ManagementPrincipal::Mcp { .. } => service::create_episode_mcp(&state.db, command).await?,
    };
    Ok((StatusCode::CREATED, Json(response)))
}

/// 在单集详情请求中验证所属层级并组装响应。
async fn episode_detail(
    State(state): State<SeriesState>,
    Path((series_id, season_id, episode_id)): Path<(String, String, String)>,
) -> Result<Json<EpisodeEnvelope>, SeriesError> {
    Ok(Json(
        service::episode_detail(
            &state.db,
            parse_uuid(series_id, SeriesError::Invalid)?,
            parse_uuid(season_id, SeriesError::Invalid)?,
            parse_uuid(episode_id, SeriesError::Invalid)?,
        )
        .await?,
    ))
}

/// 在编辑单集请求中检查草稿状态及版本后保存。
async fn update_episode(
    State(state): State<SeriesState>,
    Path((series_id, season_id, episode_id)): Path<(String, String, String)>,
    Json(input): Json<UpdateEpisodeRequest>,
) -> Result<Json<EpisodeEnvelope>, SeriesError> {
    Ok(Json(
        service::update_episode(
            &state.db,
            UpdateEpisodeCommand {
                series_id: parse_uuid(series_id, SeriesError::Invalid)?,
                season_id: parse_uuid(season_id, SeriesError::Invalid)?,
                episode_id: parse_uuid(episode_id, SeriesError::Invalid)?,
                input,
            },
        )
        .await?,
    ))
}

/// 在整剧发布请求中委托剧集状态转换。
async fn publish_series(
    State(state): State<SeriesState>,
    Path(series_id): Path<String>,
    Json(input): Json<VersionRequest>,
) -> Result<Json<SeriesResponse>, SeriesError> {
    transition_series(state, series_id, input, "published").await
}

/// 在整剧归档请求中委托剧集状态转换。
async fn archive_series(
    State(state): State<SeriesState>,
    Path(series_id): Path<String>,
    Json(input): Json<VersionRequest>,
) -> Result<Json<SeriesResponse>, SeriesError> {
    transition_series(state, series_id, input, "archived").await
}

/// 在整剧转回草稿请求中委托剧集状态转换。
async fn draft_series(
    State(state): State<SeriesState>,
    Path(series_id): Path<String>,
    Json(input): Json<VersionRequest>,
) -> Result<Json<SeriesResponse>, SeriesError> {
    transition_series(state, series_id, input, "draft").await
}

/// 在剧集状态转换请求中检查生命周期与版本并保存结果。
async fn transition_series(
    state: SeriesState,
    series_id: String,
    input: VersionRequest,
    target: &str,
) -> Result<Json<SeriesResponse>, SeriesError> {
    Ok(Json(
        service::transition_series(
            &state.db,
            &state.storage,
            &state.allowed_video_mime_types,
            parse_uuid(series_id, SeriesError::Invalid)?,
            input.version,
            target,
        )
        .await?,
    ))
}

/// 在单集发布请求中委托单集状态转换。
async fn publish_episode(
    State(state): State<SeriesState>,
    Path(ids): Path<(String, String, String)>,
    Json(input): Json<EpisodeVersionRequest>,
) -> Result<Json<EpisodeEnvelope>, SeriesError> {
    transition_episode(state, ids, input, "published").await
}

/// 在单集归档请求中委托单集状态转换。
async fn archive_episode(
    State(state): State<SeriesState>,
    Path(ids): Path<(String, String, String)>,
    Json(input): Json<EpisodeVersionRequest>,
) -> Result<Json<EpisodeEnvelope>, SeriesError> {
    transition_episode(state, ids, input, "archived").await
}

/// 在单集转回草稿请求中委托单集状态转换。
async fn draft_episode(
    State(state): State<SeriesState>,
    Path(ids): Path<(String, String, String)>,
    Json(input): Json<EpisodeVersionRequest>,
) -> Result<Json<EpisodeEnvelope>, SeriesError> {
    transition_episode(state, ids, input, "draft").await
}

/// 在单集状态转换请求中检查层级、生命周期与版本并保存结果。
async fn transition_episode(
    state: SeriesState,
    ids: (String, String, String),
    input: EpisodeVersionRequest,
    target: &str,
) -> Result<Json<EpisodeEnvelope>, SeriesError> {
    Ok(Json(
        service::transition_episode(
            &state.db,
            &state.storage,
            &state.allowed_video_mime_types,
            TransitionEpisodeCommand {
                series_id: parse_uuid(ids.0, SeriesError::Invalid)?,
                season_id: parse_uuid(ids.1, SeriesError::Invalid)?,
                episode_id: parse_uuid(ids.2, SeriesError::Invalid)?,
                expected_episode_version: input.version,
                expected_series_version: input.series_version,
                target,
            },
        )
        .await?,
    ))
}

/// 在删除单集时按层级及版本约束执行删除和媒体清理。
async fn delete_episode(
    State(state): State<SeriesState>,
    Path((series_id, season_id, episode_id)): Path<(String, String, String)>,
    Json(input): Json<VersionRequest>,
) -> Result<Json<DeleteResultResponse>, SeriesError> {
    let result = service::delete_episode(
        &state.db,
        &state.storage,
        DeleteEpisodeCommand {
            series_id: parse_uuid(series_id, SeriesError::Invalid)?,
            season_id: parse_uuid(season_id, SeriesError::Invalid)?,
            episode_id: parse_uuid(episode_id, SeriesError::Invalid)?,
            expected_episode_version: input.version,
        },
    )
    .await?;
    Ok(Json(result))
}

/// 在删除单集前统计其媒体影响。
async fn episode_delete_impact(
    State(state): State<SeriesState>,
    Path((series_id, season_id, episode_id)): Path<(String, String, String)>,
) -> Result<Json<ChildDeleteImpactResponse>, SeriesError> {
    Ok(Json(
        service::episode_delete_impact(
            &state.db,
            parse_uuid(series_id, SeriesError::Invalid)?,
            parse_uuid(season_id, SeriesError::Invalid)?,
            parse_uuid(episode_id, SeriesError::Invalid)?,
        )
        .await?,
    ))
}

/// 在删除整剧时检查生命周期与版本并清理子级媒体。
async fn delete_series(
    State(state): State<SeriesState>,
    Path(series_id): Path<String>,
    Json(input): Json<VersionRequest>,
) -> Result<Json<DeleteResultResponse>, SeriesError> {
    Ok(Json(
        service::delete_series(
            &state.db,
            &state.storage,
            parse_uuid(series_id, SeriesError::Invalid)?,
            input.version,
        )
        .await?,
    ))
}

/// 在删除预览请求中统计受影响的内容与媒体。
async fn delete_impact(
    State(state): State<SeriesState>,
    Path(series_id): Path<String>,
) -> Result<Json<DeleteImpactResponse>, SeriesError> {
    Ok(Json(
        service::delete_impact(&state.db, parse_uuid(series_id, SeriesError::Invalid)?).await?,
    ))
}
