use crate::{
    auth::{self, AuthState},
    entities::{episode, media_asset, movie, season, series},
    viewer_auth,
};
use axum::{
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use sea_orm::{
    ConnectionTrait, FromQueryResult,
    sea_query::{self, Alias, Condition, Expr, Iden, JoinType, Query, SelectStatement, UnionType},
};

/// 标记归属索引的表和字段，用于同时确认索引与实际媒体槽位。
#[derive(Iden)]
enum MediaAssetOwnership {
    Table,
    AssetId,
    OwnerKind,
    OwnerId,
    Slot,
}

/// 从查询结果读取访问条件和下载文件名，供代理判定与附件响应使用。
#[derive(FromQueryResult)]
struct OwnerAccess {
    published: bool,
    is_private: bool,
    original_name: String,
}

/// 为所有归属分支构造相同的资产键、用途和槽位条件。
fn asset_ownership(key: &str, purpose: &str) -> SelectStatement {
    let mut query = Query::select();
    query
        .from(media_asset::Entity)
        .column((media_asset::Entity, media_asset::Column::OriginalName))
        .and_where(Expr::col((media_asset::Entity, media_asset::Column::StorageKey)).eq(key))
        .and_where(Expr::col((media_asset::Entity, media_asset::Column::Purpose)).eq(purpose))
        .and_where(Expr::col((MediaAssetOwnership::Table, MediaAssetOwnership::Slot)).eq(purpose));
    join_media_asset_ownership(&mut query);
    query
}

/// 在媒体授权或目录播放资格查询中连接资产的实际归属登记，缺失记录的资产无法匹配。
pub(crate) fn join_media_asset_ownership(query: &mut SelectStatement) {
    query.join(
        JoinType::InnerJoin,
        MediaAssetOwnership::Table,
        Expr::col((MediaAssetOwnership::Table, MediaAssetOwnership::AssetId))
            .equals((media_asset::Entity, media_asset::Column::Id)),
    );
}

/// 将索引的归属类型与实际内容主键绑定，供各媒体分支验证。
fn owner_condition(kind: &str, id: impl sea_orm::sea_query::IntoColumnRef) -> Condition {
    Condition::all()
        .add(Expr::col((MediaAssetOwnership::Table, MediaAssetOwnership::OwnerKind)).eq(kind))
        .add(Expr::col((MediaAssetOwnership::Table, MediaAssetOwnership::OwnerId)).equals(id))
}

/// 将索引的槽位与内容中的真实资产引用绑定，防止陈旧索引放行。
fn slot_condition(slot: &str, asset: impl sea_orm::sea_query::IntoColumnRef) -> Condition {
    Condition::all()
        .add(Expr::col((MediaAssetOwnership::Table, MediaAssetOwnership::Slot)).eq(slot))
        .add(Expr::col(asset).equals((media_asset::Entity, media_asset::Column::Id)))
}

/// 在已知槽位时同时绑定归属类型、主键和实际媒体引用，供媒体授权和助手目录复用。
pub(crate) fn owned_slot_condition(
    kind: &str,
    id: impl sea_orm::sea_query::IntoColumnRef,
    slot: &str,
    asset: impl sea_orm::sea_query::IntoColumnRef,
) -> Condition {
    owner_condition(kind, id).add(slot_condition(slot, asset))
}

/// 为授权查询构造有效发布状态条件，供电影、剧集和单集复用。
fn published(
    status: impl sea_orm::sea_query::IntoColumnRef,
    published_at: impl sea_orm::sea_query::IntoColumnRef,
) -> sea_orm::sea_query::SimpleExpr {
    Expr::col(status)
        .eq("published")
        .and(Expr::col(published_at).is_not_null())
}

/// 将三个归属类型合并到单条查询，确保槽位和内容状态来自同一数据库快照。
fn owner_query(key: &str, purpose: &str) -> SelectStatement {
    let series_published = published(
        (series::Entity, series::Column::Status),
        (series::Entity, series::Column::PublishedAt),
    );
    let mut movie_owner = asset_ownership(key, purpose);
    movie_owner
        .expr_as(
            published(
                (movie::Entity, movie::Column::Status),
                (movie::Entity, movie::Column::PublishedAt),
            ),
            Alias::new("published"),
        )
        .column((movie::Entity, movie::Column::IsPrivate))
        .join(
            JoinType::InnerJoin,
            movie::Entity,
            owner_condition("movie", (movie::Entity, movie::Column::Id)).add(
                Condition::any()
                    .add(slot_condition(
                        "poster",
                        (movie::Entity, movie::Column::PosterAssetId),
                    ))
                    .add(slot_condition(
                        "video",
                        (movie::Entity, movie::Column::VideoAssetId),
                    ))
                    .add(slot_condition(
                        "subtitle",
                        (movie::Entity, movie::Column::SubtitleAssetId),
                    )),
            ),
        );

    let mut series_owner = asset_ownership(key, purpose);
    series_owner
        .expr_as(series_published.clone(), Alias::new("published"))
        .column((series::Entity, series::Column::IsPrivate))
        .join(
            JoinType::InnerJoin,
            series::Entity,
            owned_slot_condition(
                "series",
                (series::Entity, series::Column::Id),
                "poster",
                (series::Entity, series::Column::PosterAssetId),
            ),
        );

    let mut episode_owner = asset_ownership(key, purpose);
    episode_owner
        .expr_as(
            series_published.and(published(
                (episode::Entity, episode::Column::Status),
                (episode::Entity, episode::Column::PublishedAt),
            )),
            Alias::new("published"),
        )
        .column((series::Entity, series::Column::IsPrivate))
        .join(
            JoinType::InnerJoin,
            episode::Entity,
            owner_condition("episode", (episode::Entity, episode::Column::Id)).add(
                Condition::any()
                    .add(slot_condition(
                        "video",
                        (episode::Entity, episode::Column::VideoAssetId),
                    ))
                    .add(slot_condition(
                        "subtitle",
                        (episode::Entity, episode::Column::SubtitleAssetId),
                    )),
            ),
        )
        .join(
            JoinType::InnerJoin,
            season::Entity,
            Expr::col((season::Entity, season::Column::Id))
                .equals((episode::Entity, episode::Column::SeasonId)),
        )
        .join(
            JoinType::InnerJoin,
            series::Entity,
            Expr::col((series::Entity, series::Column::Id))
                .equals((season::Entity, season::Column::SeriesId)),
        );

    movie_owner
        .union(UnionType::All, series_owner)
        .union(UnionType::All, episode_owner);
    movie_owner
}

/// 在代理请求媒体授权时返回允许或隐藏资源的结果，并禁止共享缓存。
pub(super) async fn authorize(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // 授权查询异常也按拒绝处理，避免数据库或请求头错误暴露媒体存在性。
    let (status, mut response_headers) = authorized_headers(&state, &headers)
        .await
        .map_or((StatusCode::NOT_FOUND, HeaderMap::new()), |headers| {
            (StatusCode::NO_CONTENT, headers)
        });
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    (status, response_headers)
}

/// 复用可信代理边界，避免直接请求内部接口自行启动媒体任务。
pub(super) fn trusted_proxy(state: &AuthState, headers: &HeaderMap) -> bool {
    state.trust_proxy_headers
        && single_header(headers, "x-movie-harbor-proxy-token")
            .zip(state.trusted_proxy_secret_digest.as_deref())
            .is_some_and(|(token, digest)| auth::csrf::matches(token, digest))
}

/// 在媒体授权请求中将 HLS 文件映射到受控原片，并应用同一套访问策略。
async fn authorized_headers(state: &AuthState, headers: &HeaderMap) -> Option<HeaderMap> {
    if !trusted_proxy(state, headers) {
        return None;
    }
    let uri = single_header(headers, "x-forwarded-uri")?;
    // 系统生成的 URL 是 ASCII 且无需解码，不归一化不可信请求路径。
    if !uri.is_ascii() || uri.contains('#') {
        return None;
    }
    let path = uri.split_once('?').map_or(uri, |(path, _)| path);
    let path = path.strip_prefix("/media/")?;
    let download = path.strip_prefix("download/");
    let key = if download.is_none() {
        super::hls::original_key(path).unwrap_or(path)
    } else {
        download?
    };
    let (purpose, _) = key.split_once('/')?;
    let owner = authorize_asset(state, headers, key, purpose, download.is_some()).await?;
    let mut response_headers = HeaderMap::new();
    if download.is_some() {
        let (_, fallback) = key.rsplit_once('/')?;
        response_headers.insert(
            header::CONTENT_DISPOSITION,
            attachment_disposition(&owner.original_name, fallback)?,
        );
    }
    Some(response_headers)
}

/// 在生成播放清单前校验原片归属。代理信任由入口验证。
pub(super) async fn can_stream_video(state: &AuthState, headers: &HeaderMap, key: &str) -> bool {
    authorize_asset(state, headers, key, "video", false)
        .await
        .is_some()
}

/// 统一查询受控资产的真实归属、发布状态和会话权限。
async fn authorize_asset(
    state: &AuthState,
    headers: &HeaderMap,
    key: &str,
    purpose: &str,
    download: bool,
) -> Option<OwnerAccess> {
    super::path::controlled_media_url(key, purpose)?;
    // 下载只接受视频和字幕，并在读取资产元数据前验证独立管理员会话。
    let admin = auth::session::authenticate(&state.db, headers)
        .await
        .is_ok();
    if download && (!admin || !matches!(purpose, "video" | "subtitle")) {
        return None;
    }
    let statement = state
        .db
        .get_database_backend()
        .build(&owner_query(key, purpose));
    let mut rows = OwnerAccess::find_by_statement(statement)
        .all(&state.db)
        .await
        .ok()?;
    if rows.len() != 1 {
        // 归属缺失或不唯一均无法证明槽位有效，不能继续授权。
        return None;
    }
    let owner = rows.pop()?;
    // 普通用户会话只扩展已发布私密媒体的在线播放权限。
    if !admin
        && (!owner.published
            || (owner.is_private
                && viewer_auth::session::authenticate_optional(&state.db, headers)
                    .await
                    .ok()?
                    .is_none()))
    {
        return None;
    }
    Some(owner)
}

/// 下载授权成功后生成附件文件名。受控键提供安全的 ASCII 回退值。
fn attachment_disposition(original_name: &str, fallback: &str) -> Option<HeaderValue> {
    let name: String = original_name
        .chars()
        .filter(|character| !character.is_control())
        .map(|character| match character {
            '/' | '\\' => '_',
            safe => safe,
        })
        .collect();
    let name = name.trim();
    let name = if matches!(name, "" | "." | "..") {
        fallback
    } else {
        name
    };
    let mut disposition = format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''");
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            disposition.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(disposition, "%{byte:02X}").ok()?;
        }
    }
    HeaderValue::from_str(&disposition).ok()
}

/// 在检查代理请求头时只接受单个有效字符串值，歧义时拒绝。
fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}
