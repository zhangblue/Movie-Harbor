use super::{
    dto::{CatalogKind, CatalogSort, PublicGenre, media_url},
    query::{
        apply_catalog_order, apply_genre_filter, count_candidates, genres_for, matching_source,
        published_source, query_models, require_published_episode,
    },
};
use crate::{
    content::literal_contains_pattern,
    entities::{episode, media_asset, movie, season, series},
    media::{join_media_asset_ownership, owned_slot_condition},
};
use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseConnection, DbErr, FromQueryResult, IsolationLevel,
    TransactionTrait,
    sea_query::{
        Alias, Asterisk, CommonTableExpression, Expr, IntoColumnRef, JoinType, Order, Query,
        SelectStatement, SimpleExpr, UnionType, WithClause, extension::postgres::PgBinOper,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

/// 表示助手查询使用的题材匹配方式。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentGenreMatch {
    #[default]
    Any,
    All,
}

/// 表示助手查询对已获授权内容施加的访问范围筛选。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentVisibility {
    #[default]
    All,
    Public,
    Private,
}

/// 承载助手的目录检索条件；年份和分钟的上下限都包含端点。
#[derive(Clone, Debug)]
pub struct AgentCatalogFilter {
    pub kind: CatalogKind,
    pub keyword: Option<String>,
    pub genre_ids: Vec<Uuid>,
    pub genre_match: AgentGenreMatch,
    pub year_min: Option<i32>,
    pub year_max: Option<i32>,
    pub min_duration_minutes: Option<i32>,
    pub max_duration_minutes: Option<i32>,
    pub visibility: AgentVisibility,
    pub sort: CatalogSort,
    pub page: u64,
    pub size: u64,
}

impl Default for AgentCatalogFilter {
    /// 开始独立查询时默认查全部可见类型，按最近发布取首批五条。
    fn default() -> Self {
        Self {
            kind: CatalogKind::All,
            keyword: None,
            genre_ids: Vec::new(),
            genre_match: AgentGenreMatch::Any,
            year_min: None,
            year_max: None,
            min_duration_minutes: None,
            max_duration_minutes: None,
            visibility: AgentVisibility::All,
            sort: CatalogSort::Recent,
            page: 1,
            size: 5,
        }
    }
}

/// 标识查询批次中的作品，供历史恢复和序号回读使用。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentContentRef {
    Movie(Uuid),
    Series(Uuid),
}

/// 标识能够交给现有站内播放器的电影或剧集单集。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentPlaybackTarget {
    Movie { movie_id: Uuid },
    Series { series_id: Uuid, episode_id: Uuid },
}

/// 承载助手展示与详情回读所需的一张可播放结果卡。
#[derive(Clone, Debug)]
pub struct AgentCatalogCard {
    pub content: AgentContentRef,
    pub is_private: bool,
    pub name: String,
    pub synopsis: String,
    pub year: Option<i32>,
    pub duration_seconds: Option<i32>,
    pub poster_url: Option<String>,
    pub genres: Vec<PublicGenre>,
    pub playback: AgentPlaybackTarget,
}

/// 承载同一只读快照中的总数与当前批，用于新的查询轮次。
#[derive(Debug)]
pub struct AgentCatalogPage {
    pub page: u64,
    pub size: u64,
    pub total: u64,
    pub items: Vec<AgentCatalogCard>,
}

/// 在助手开始新查询或主动翻批时读取可播放目录。
pub async fn search(
    db: &DatabaseConnection,
    filter: &AgentCatalogFilter,
    include_private: bool,
) -> Result<AgentCatalogPage, DbErr> {
    let items_query = agent_items_query(filter, include_private)?;
    // 计数、当前批媒体投影和题材必须共享快照，以免并发归档或改写媒体后出现半旧卡片。
    let snapshot = db
        .begin_with_config(
            Some(IsolationLevel::RepeatableRead),
            Some(AccessMode::ReadOnly),
        )
        .await?;
    let total = count_candidates(&snapshot, search_candidates(filter, include_private)).await?;
    let items = load_cards(&snapshot, &items_query).await?;
    snapshot.commit().await?;
    Ok(AgentCatalogPage {
        page: filter.page,
        size: filter.size,
        total,
        items,
    })
}

/// 在恢复历史或读取指定序号时重查当前可见的播放资格。
pub async fn rehydrate(
    db: &DatabaseConnection,
    refs: &[AgentContentRef],
    include_private: bool,
) -> Result<Vec<Option<AgentCatalogCard>>, DbErr> {
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    let source = |kind| {
        let ids = refs
            .iter()
            .filter_map(move |content| match (kind, content) {
                (CatalogKind::Movie, AgentContentRef::Movie(id))
                | (CatalogKind::Series, AgentContentRef::Series(id)) => Some(*id),
                _ => None,
            });
        let mut source = playable_source(kind, true, include_private);
        source.and_where(Expr::col(Alias::new("id")).is_in(ids));
        source
    };
    let mut candidates = source(CatalogKind::Movie);
    candidates.union(UnionType::All, source(CatalogKind::Series));
    let query = project_cards(candidates, None);
    // 先批量回查卡片及题材，再按历史引用排列以保留失效项位置。
    let snapshot = db
        .begin_with_config(
            Some(IsolationLevel::RepeatableRead),
            Some(AccessMode::ReadOnly),
        )
        .await?;
    let cards = load_cards(&snapshot, &query)
        .await?
        .into_iter()
        .map(|card| (card.content, card))
        .collect::<HashMap<_, _>>();
    snapshot.commit().await?;
    Ok(refs
        .iter()
        .map(|content| cards.get(content).cloned())
        .collect())
}

/// 构造助手实际使用的分页语句，供集成测试验证 PostgreSQL 的连接执行范围。
pub fn agent_items_query(
    filter: &AgentCatalogFilter,
    include_private: bool,
) -> Result<SelectStatement, DbErr> {
    let offset = filter
        .page
        .checked_sub(1)
        .and_then(|pages| pages.checked_mul(filter.size))
        .filter(|offset| i64::try_from(*offset).is_ok())
        .ok_or_else(|| DbErr::Custom("invalid agent catalog page".into()))?;
    if !(1..=10).contains(&filter.size) {
        return Err(DbErr::Custom("invalid agent catalog batch size".into()));
    }

    let mut page = Query::select();
    page.column(Asterisk).from_subquery(
        search_candidates(filter, include_private),
        Alias::new("candidates"),
    );
    apply_catalog_order(&mut page, filter.sort, None);
    page.offset(offset).limit(filter.size);
    Ok(project_cards(page.to_owned(), Some(filter.sort)))
}

/// 在计数或取批次前组合可见性、结构化条件、关键词和播放资格。
fn search_candidates(filter: &AgentCatalogFilter, include_private: bool) -> SelectStatement {
    let allow_public = filter.visibility != AgentVisibility::Private;
    let allow_private = include_private && filter.visibility != AgentVisibility::Public;
    let pattern = literal_contains_pattern(filter.keyword.as_deref());
    let mut genre_ids = filter.genre_ids.clone();
    genre_ids.sort_unstable();
    genre_ids.dedup();
    let source = |kind| {
        let mut candidate = playable_source(kind, allow_public, allow_private);
        if let Some(year) = filter.year_min {
            candidate.and_where(Expr::col(Alias::new("year")).gte(year));
        }
        if let Some(year) = filter.year_max {
            candidate.and_where(Expr::col(Alias::new("year")).lte(year));
        }
        if let Some(minutes) = filter.min_duration_minutes {
            candidate
                .and_where(Expr::col(Alias::new("duration_seconds")).gte(i64::from(minutes) * 60));
        }
        if let Some(minutes) = filter.max_duration_minutes {
            candidate
                .and_where(Expr::col(Alias::new("duration_seconds")).lte(i64::from(minutes) * 60));
        }
        apply_genre_filter(
            &mut candidate,
            kind,
            &genre_ids,
            filter.genre_match == AgentGenreMatch::All,
        );
        matching_source(candidate, pattern.as_deref())
    };

    if filter.min_duration_minutes.is_some() || filter.max_duration_minutes.is_some() {
        // 目录层保证任何时长条件只运行在电影上；明确的剧集时长请求由动作层在调用前拒绝。
        if filter.kind == CatalogKind::Series {
            return playable_source(CatalogKind::Series, false, false);
        }
        return source(CatalogKind::Movie);
    }
    match filter.kind {
        CatalogKind::All => {
            let mut candidates = source(CatalogKind::Movie);
            candidates.union(UnionType::All, source(CatalogKind::Series));
            candidates
        }
        kind => source(kind),
    }
}

/// 在实时搜索和历史回读开始时限定作品的发布状态、可见范围和播放资格。
fn playable_source(kind: CatalogKind, allow_public: bool, allow_private: bool) -> SelectStatement {
    let mut source = published_source(kind, allow_public, allow_private);
    source.column(Alias::new("synopsis"));
    match kind {
        CatalogKind::Movie => {
            source
                .column(movie::Column::DurationSeconds)
                .and_where(valid_video(
                    "movie",
                    (movie::Entity, movie::Column::Id),
                    (movie::Entity, movie::Column::VideoAssetId),
                ));
        }
        CatalogKind::Series => {
            source
                .expr_as(Expr::cust("NULL::integer"), Alias::new("duration_seconds"))
                .and_where(Expr::exists(playable_episodes((
                    series::Entity,
                    series::Column::Id,
                ))));
        }
        CatalogKind::All => unreachable!("playable_source requires one content type"),
    }
    source
}

/// 在确定播放资格时检查媒体授权所需归属、实际视频槽位和可生成 URL 的存储键。
fn valid_video(
    owner_kind: &str,
    owner_id: impl IntoColumnRef,
    asset_id: impl IntoColumnRef,
) -> SimpleExpr {
    // 与 media::path 的视频键规则一致，数据库可在计数前排除不能生成播放器媒体 URL 的键。
    let storage_key_pattern = r"^video/([0-9a-f]{2})/\1[0-9a-f]{30}\.(mp4|webm|ogv)$";
    let mut assets = Query::select();
    assets
        .expr(Expr::val(1))
        .from(media_asset::Entity)
        .and_where(Expr::col((media_asset::Entity, media_asset::Column::Purpose)).eq("video"))
        .and_where(
            Expr::col((media_asset::Entity, media_asset::Column::StorageKey))
                .binary(PgBinOper::Regex, Expr::val(storage_key_pattern)),
        )
        .cond_where(owned_slot_condition(
            owner_kind, owner_id, "video", asset_id,
        ));
    // 绑定的授权记录与内容槽位需同时成立，避免旧归属把无法播放的候选带入分页。
    join_media_asset_ownership(&mut assets);
    Expr::exists(assets)
}

/// 为剧集资格判断或首个播放目标筛选同一组有效单集。
fn playable_episodes(series_id: impl IntoColumnRef) -> SelectStatement {
    let mut query = Query::select();
    query
        .column((episode::Entity, episode::Column::Id))
        .from(season::Entity)
        .join(
            JoinType::InnerJoin,
            episode::Entity,
            Expr::col((episode::Entity, episode::Column::SeasonId))
                .equals((season::Entity, season::Column::Id)),
        )
        .and_where(valid_video(
            "episode",
            (episode::Entity, episode::Column::Id),
            (episode::Entity, episode::Column::VideoAssetId),
        ))
        .and_where(Expr::col((season::Entity, season::Column::SeriesId)).equals(series_id));
    require_published_episode(&mut query);
    query
}

/// 固化分页或历史引用结果后再批量连接海报和剧集的首个播放目标。
fn project_cards(items: SelectStatement, sort: Option<CatalogSort>) -> SelectStatement {
    let items_table = Alias::new("agent_items");
    let poster = Alias::new("poster");
    let first = Alias::new("first_episode");
    let items_cte = CommonTableExpression::new()
        .table_name(items_table.clone())
        .query(items)
        .materialized(true)
        .to_owned();
    let is_series = Expr::col((items_table.clone(), Alias::new("kind"))).eq("series");
    let mut first_episode = playable_episodes((items_table.clone(), Alias::new("id")));
    // 只在当前批剧集上取首个播放目标，按季号、集号和 ID 消除顺序并列。
    first_episode
        .and_where(is_series)
        .order_by((season::Entity, season::Column::Number), Order::Asc)
        .order_by((episode::Entity, episode::Column::Number), Order::Asc)
        .order_by((episode::Entity, episode::Column::Id), Order::Asc)
        .limit(1);
    let mut query = Query::select();
    query
        .column((items_table.clone(), Asterisk))
        .expr_as(
            Expr::col((poster.clone(), media_asset::Column::StorageKey)),
            Alias::new("poster_storage_key"),
        )
        .expr_as(
            Expr::col((first.clone(), episode::Column::Id)),
            Alias::new("episode_id"),
        )
        .from(items_table.clone())
        .join_as(
            JoinType::LeftJoin,
            media_asset::Entity,
            poster.clone(),
            Expr::col((poster, media_asset::Column::Id))
                .equals((items_table.clone(), Alias::new("poster_asset_id"))),
        )
        .join_lateral(
            JoinType::LeftJoin,
            first_episode,
            first,
            SimpleExpr::Constant(true.into()),
        )
        .with_cte(WithClause::new().cte(items_cte).to_owned());
    if let Some(sort) = sort {
        apply_catalog_order(&mut query, sort, Some(items_table));
    }
    query
}

/// 承载批量投影后用于组装助手卡片的数据库行。
#[derive(FromQueryResult)]
struct AgentCatalogRow {
    id: Uuid,
    kind: String,
    is_private: bool,
    name: String,
    synopsis: String,
    year: Option<i32>,
    duration_seconds: Option<i32>,
    poster_storage_key: Option<String>,
    episode_id: Option<Uuid>,
}

/// 在同一快照中批量读取卡片与题材，并把播放目标转换为受限标识。
async fn load_cards(
    db: &impl ConnectionTrait,
    query: &SelectStatement,
) -> Result<Vec<AgentCatalogCard>, DbErr> {
    let rows = query_models::<AgentCatalogRow>(db, query).await?;
    let refs = rows
        .iter()
        .map(|row| (row.kind.as_str(), row.id))
        .collect::<Vec<_>>();
    let mut genres = genres_for(db, &refs).await?;
    rows.into_iter()
        .map(|row| {
            let (content, playback) = match (row.kind.as_str(), row.episode_id) {
                ("movie", _) => (
                    AgentContentRef::Movie(row.id),
                    AgentPlaybackTarget::Movie { movie_id: row.id },
                ),
                ("series", Some(episode_id)) => (
                    AgentContentRef::Series(row.id),
                    AgentPlaybackTarget::Series {
                        series_id: row.id,
                        episode_id,
                    },
                ),
                // 同一快照内资格和投影使用同一查询；意外缺失属于查询错误，应让整批重试。
                _ => {
                    return Err(DbErr::Custom(
                        "agent catalog candidate has no playback target".into(),
                    ));
                }
            };
            Ok(AgentCatalogCard {
                content,
                playback,
                is_private: row.is_private,
                name: row.name,
                synopsis: row.synopsis,
                year: row.year,
                duration_seconds: row.duration_seconds,
                poster_url: media_url(row.poster_storage_key, "poster"),
                genres: genres.remove(&(row.kind, row.id)).unwrap_or_default(),
            })
        })
        .collect()
}
