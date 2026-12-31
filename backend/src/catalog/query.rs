use super::dto::{
    CatalogCard, CatalogFacets, CatalogFilter, CatalogKind, CatalogPage, CatalogSort, MovieDetail,
    PublicEpisode, PublicGenre, PublicSeason, SeriesDetail, media_url, public_genre,
    published_at_string,
};
use crate::entities::{
    episode, genre, media_asset, movie, movie_genre, season, series, series_genre,
};
use crate::screen_info;
use chrono::{DateTime, FixedOffset};
use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseConnection, DbErr, FromQueryResult, IsolationLevel,
    TransactionTrait,
    sea_query::{
        Alias, Asterisk, BinOper, CommonTableExpression, Expr, Func, JoinType, NullOrdering, Order,
        Query, SelectStatement, SimpleExpr, UnionType, WithClause,
    },
};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

// 根据待查类型构造已发布内容的查询基础，供目录卡片、计数和片名名单共享。
pub(super) fn published_source(
    kind: CatalogKind,
    allow_public: bool,
    allow_private: bool,
) -> SelectStatement {
    let mut query = Query::select();
    match kind {
        CatalogKind::Movie => query.from(movie::Entity),
        CatalogKind::Series => query.from(series::Entity),
        CatalogKind::All => unreachable!("published_source requires a single content type"),
    };
    query
        .columns(
            [
                "id",
                "name",
                "year",
                "is_private",
                "poster_asset_id",
                "published_at",
            ]
            .map(Alias::new),
        )
        .expr_as(
            Expr::val(kind.as_str()).cast_as(Alias::new("text")),
            Alias::new("kind"),
        )
        .and_where(Expr::col(Alias::new("status")).eq(SimpleExpr::Constant("published".into())))
        .and_where(Expr::col(Alias::new("published_at")).is_not_null());
    match (allow_public, allow_private) {
        (true, true) => {}
        (false, false) => {
            query.and_where(SimpleExpr::Constant(false.into()));
        }
        (public, _) => {
            query.and_where(
                Expr::col(Alias::new("is_private")).eq(SimpleExpr::Constant((!public).into())),
            );
        }
    }
    query
}

// 生成 PostgreSQL 小写匹配和显式转义表达式，以继续使用规范化搜索索引。
fn name_match(column: &'static str, pattern: &str, operator: BinOper) -> SimpleExpr {
    let escaped = SimpleExpr::from(Func::lower(Expr::val(pattern)))
        .binary(BinOper::Escape, SimpleExpr::Constant("!".into()));
    SimpleExpr::from(Func::lower(Expr::col(Alias::new(column)))).binary(operator, escaped)
}

// 为单类目录查询组合名称与简介匹配，分支互斥以防同一作品重复出现。
pub(super) fn matching_source(source: SelectStatement, pattern: Option<&str>) -> SelectStatement {
    let Some(pattern) = pattern else {
        return source;
    };
    let mut by_name = source.clone();
    by_name.and_where(name_match("name", pattern, BinOper::Like));
    let mut by_synopsis = source;
    by_synopsis
        .and_where(name_match("synopsis", pattern, BinOper::Like))
        .and_where(name_match("name", pattern, BinOper::NotLike));
    by_name.union(UnionType::All, by_synopsis);
    by_name
}

// 为单类发布集合应用年份和题材 OR 条件，供计数与分页复用同一筛选语义。
fn filtered_source(
    kind: CatalogKind,
    allow_public: bool,
    allow_private: bool,
    pattern: Option<&str>,
    year: Option<i32>,
    genre_ids: &[Uuid],
) -> SelectStatement {
    let mut source = published_source(kind, allow_public, allow_private);
    // 只把分值带入目录分页，不为首页查询整份演职人员资料。
    source.expr_as(
        Expr::cust("(screen_info ->> 'douban_rating')::double precision"),
        Alias::new("douban_rating"),
    );
    if let Some(year) = year {
        source.and_where(Expr::col(Alias::new("year")).eq(year));
    }
    apply_genre_filter(&mut source, kind, genre_ids, false);
    // 最后拆分名称和简介搜索分支，使两侧都继承上面的结构化筛选条件。
    matching_source(source, pattern)
}

// 为分页候选添加题材过滤；全部匹配时用关系表主键保证每个题材只计一次。
pub(super) fn apply_genre_filter(
    source: &mut SelectStatement,
    kind: CatalogKind,
    genre_ids: &[Uuid],
    require_all: bool,
) {
    if genre_ids.is_empty() {
        return;
    }
    let mut matches = Query::select();
    match kind {
        CatalogKind::Movie => {
            matches
                .from(movie_genre::Entity)
                .and_where(
                    Expr::col((movie_genre::Entity, movie_genre::Column::MovieId))
                        .equals((movie::Entity, movie::Column::Id)),
                )
                .and_where(
                    Expr::col((movie_genre::Entity, movie_genre::Column::GenreId))
                        .is_in(genre_ids.iter().copied()),
                );
        }
        CatalogKind::Series => {
            matches
                .from(series_genre::Entity)
                .and_where(
                    Expr::col((series_genre::Entity, series_genre::Column::SeriesId))
                        .equals((series::Entity, series::Column::Id)),
                )
                .and_where(
                    Expr::col((series_genre::Entity, series_genre::Column::GenreId))
                        .is_in(genre_ids.iter().copied()),
                );
        }
        CatalogKind::All => unreachable!("apply_genre_filter requires one content type"),
    }
    // 全部匹配由聚合 HAVING 决定是否存在结果行；任一匹配可在第一条关系命中时结束。
    matches.expr(Expr::val(1));
    if require_all {
        matches.and_having(Expr::expr(Func::count(Expr::col(Asterisk))).eq(genre_ids.len() as u64));
    }
    source.and_where(Expr::exists(matches));
}

// 将目录稳定排序附加到查询，供分支窗口、统一分页与最终媒体连接保持一致。
pub(super) fn apply_catalog_order(
    query: &mut SelectStatement,
    sort: CatalogSort,
    table: Option<Alias>,
) {
    // 最终查询连接海报表后存在同名 ID，因此按调用阶段决定是否限定分页表别名。
    let column = |name: &'static str| -> SimpleExpr {
        match &table {
            Some(table) => Expr::col((table.clone(), Alias::new(name))),
            None => Expr::col(Alias::new(name)),
        }
        .into()
    };
    match sort {
        CatalogSort::Recent => {
            query.order_by_expr(column("published_at"), Order::Desc);
        }
        CatalogSort::YearDesc => {
            query.order_by_expr_with_nulls(column("year"), Order::Desc, NullOrdering::Last);
            query.order_by_expr(column("published_at"), Order::Desc);
        }
        CatalogSort::YearAsc => {
            query.order_by_expr_with_nulls(column("year"), Order::Asc, NullOrdering::Last);
            query.order_by_expr(column("published_at"), Order::Desc);
        }
        CatalogSort::NameAsc => {
            query.order_by_expr(SimpleExpr::from(Func::lower(column("name"))), Order::Asc);
            query.order_by_expr(column("name"), Order::Asc);
        }
    }
    query
        .order_by_expr(column("kind"), Order::Asc)
        .order_by_expr(column("id"), Order::Asc);
}

// 汇总目录候选查询的可见性、筛选、排序与窗口选项，避免调用点遗漏任一约束。
struct CatalogSourceOptions<'a> {
    kind: CatalogKind,
    allow_public: bool,
    allow_private: bool,
    pattern: Option<&'a str>,
    year: Option<i32>,
    genre_ids: &'a [Uuid],
    sort: CatalogSort,
    window: Option<u64>,
}

// 合并分类查询，分页时先为每类应用安全窗口，避免给后续媒体连接传入无界集合。
fn catalog_sources(options: CatalogSourceOptions<'_>) -> SelectStatement {
    let CatalogSourceOptions {
        kind,
        allow_public,
        allow_private,
        pattern,
        year,
        genre_ids,
        sort,
        window,
    } = options;
    let source = |kind| {
        let query = filtered_source(kind, allow_public, allow_private, pattern, year, genre_ids);
        let Some(window) = window else { return query };
        let mut bounded = Query::select();
        bounded
            .column(Asterisk)
            .from_subquery(query, Alias::new("matches"));
        apply_catalog_order(&mut bounded, sort, None);
        bounded.limit(window).to_owned()
    };
    match kind {
        CatalogKind::All => {
            // 聚合前包住两侧窗口，避免第一个分支的 LIMIT 被解释为 UNION 全体的限制。
            let bounded = |kind| {
                let query = source(kind);
                if window.is_none() {
                    query
                } else {
                    Query::select()
                        .column(Asterisk)
                        .from_subquery(query, Alias::new("bounded"))
                        .to_owned()
                }
            };
            let mut query = bounded(CatalogKind::Movie);
            query.union(UnionType::All, bounded(CatalogKind::Series));
            query
        }
        kind => source(kind),
    }
}

/// 构造实际分页语句，集成测试可用同一构建结果验证索引和媒体连接规模。
pub fn catalog_items_query(filter: &CatalogFilter, include_private: bool) -> SelectStatement {
    let candidates = Alias::new("candidates");
    let page = Alias::new("page");
    let media = Alias::new("poster");
    let candidates_cte = CommonTableExpression::new()
        .table_name(candidates.clone())
        .query(catalog_sources(CatalogSourceOptions {
            kind: filter.kind,
            allow_public: !filter.private_only,
            allow_private: include_private,
            pattern: filter.search_pattern.as_deref(),
            year: filter.year,
            genre_ids: &filter.genre_ids,
            sort: filter.sort,
            window: Some(filter.window),
        }))
        .to_owned();
    let mut page_query = Query::select();
    page_query.column(Asterisk).from(candidates);
    apply_catalog_order(&mut page_query, filter.sort, None);
    page_query.offset(filter.offset).limit(filter.size);
    // 固化分页结果后才读取海报，以免 PostgreSQL 将媒体连接提前到分页之前。
    let page_cte = CommonTableExpression::new()
        .table_name(page.clone())
        .query(page_query)
        .materialized(true)
        .to_owned();
    let clause = WithClause::new()
        .cte(candidates_cte)
        .cte(page_cte)
        .to_owned();
    let mut query = Query::select();
    query
        .column((page.clone(), Asterisk))
        .expr_as(
            Expr::col((media.clone(), media_asset::Column::StorageKey)),
            Alias::new("poster_storage_key"),
        )
        .from(page.clone())
        .join_as(
            JoinType::LeftJoin,
            media_asset::Entity,
            media.clone(),
            Expr::col((media, media_asset::Column::Id))
                .equals((page.clone(), Alias::new("poster_asset_id"))),
        )
        .with_cte(clause);
    apply_catalog_order(&mut query, filter.sort, Some(page));
    query.to_owned()
}

// 生成电影或剧集详情查询，复用发布规则并按需加入电影视频。
fn detail_query(kind: CatalogKind, id: Uuid, include_private: bool) -> SelectStatement {
    let mut content = published_source(kind, true, include_private);
    content
        .columns([Alias::new("synopsis"), Alias::new("screen_info")])
        .and_where(Expr::col(Alias::new("id")).eq(id));
    if kind == CatalogKind::Movie {
        content.columns([
            movie::Column::DurationSeconds,
            movie::Column::VideoAssetId,
            movie::Column::SubtitleAssetId,
        ]);
    }
    let item = Alias::new("item");
    let poster = Alias::new("poster");
    let mut query = Query::select();
    query
        .column((item.clone(), Asterisk))
        .from_subquery(content, item.clone())
        .expr_as(
            Expr::col((poster.clone(), media_asset::Column::StorageKey)),
            Alias::new("poster_storage_key"),
        )
        .join_as(
            JoinType::LeftJoin,
            media_asset::Entity,
            poster.clone(),
            Expr::col((poster, media_asset::Column::Id))
                .equals((item.clone(), Alias::new("poster_asset_id"))),
        );
    if kind == CatalogKind::Movie {
        let video = Alias::new("video");
        query
            .expr_as(
                Expr::col((video.clone(), media_asset::Column::StorageKey)),
                Alias::new("video_storage_key"),
            )
            .join_as(
                JoinType::LeftJoin,
                media_asset::Entity,
                video.clone(),
                Expr::col((video, media_asset::Column::Id))
                    .equals((item.clone(), movie::Column::VideoAssetId)),
            );
        // 字幕可选，左连接保持无字幕电影的详情可见。
        join_subtitle(&mut query, (item, movie::Column::SubtitleAssetId));
    }
    query
}

// 已确认可见的父剧集仍在当前事务快照内，按季、集顺序读取有效发布单集。
fn episode_query(id: Uuid) -> SelectStatement {
    let mut query = Query::select();
    query
        .expr_as(
            Expr::col((season::Entity, season::Column::Id)),
            Alias::new("season_id"),
        )
        .expr_as(
            Expr::col((season::Entity, season::Column::Number)),
            Alias::new("season_number"),
        )
        .expr_as(
            Expr::col((season::Entity, season::Column::Name)),
            Alias::new("season_name"),
        )
        .columns(
            [
                episode::Column::Id,
                episode::Column::Number,
                episode::Column::Name,
                episode::Column::DurationSeconds,
            ]
            .map(|column| (episode::Entity, column)),
        )
        .expr_as(
            Expr::col((media_asset::Entity, media_asset::Column::StorageKey)),
            Alias::new("video_storage_key"),
        )
        .from(season::Entity)
        .join(
            JoinType::InnerJoin,
            episode::Entity,
            Expr::col((episode::Entity, episode::Column::SeasonId))
                .equals((season::Entity, season::Column::Id)),
        )
        .join(
            JoinType::LeftJoin,
            media_asset::Entity,
            Expr::col((media_asset::Entity, media_asset::Column::Id))
                .equals((episode::Entity, episode::Column::VideoAssetId)),
        )
        .and_where(Expr::col((season::Entity, season::Column::SeriesId)).eq(id))
        .order_by((season::Entity, season::Column::Number), Order::Asc)
        .order_by((season::Entity, season::Column::Id), Order::Asc)
        .order_by((episode::Entity, episode::Column::Number), Order::Asc)
        .order_by((episode::Entity, episode::Column::Id), Order::Asc);
    require_published_episode(&mut query);
    // 单集字幕和视频一起读取，始终来自同一个可见性快照。
    join_subtitle(
        &mut query,
        (episode::Entity, episode::Column::SubtitleAssetId),
    );
    query
}

// 详情与助手查询在遍历季集时都用同一发布状态约束。
pub(super) fn require_published_episode(query: &mut SelectStatement) {
    query
        .and_where(
            Expr::col((episode::Entity, episode::Column::Status))
                .eq(SimpleExpr::Constant("published".into())),
        )
        .and_where(Expr::col((episode::Entity, episode::Column::PublishedAt)).is_not_null());
}

// 在详情查询中添加可选的字幕存储键，过滤用途不符的资产。
fn join_subtitle(query: &mut SelectStatement, asset_id: impl sea_orm::sea_query::IntoColumnRef) {
    let subtitle = Alias::new("subtitle");
    query
        .expr_as(
            Expr::col((subtitle.clone(), media_asset::Column::StorageKey)),
            Alias::new("subtitle_storage_key"),
        )
        .join_as(
            JoinType::LeftJoin,
            media_asset::Entity,
            subtitle.clone(),
            Expr::col((subtitle.clone(), media_asset::Column::Id))
                .equals(asset_id)
                .and(Expr::col((subtitle, media_asset::Column::Purpose)).eq("subtitle")),
        );
}

#[derive(Debug, FromQueryResult)]
// 承载目录列表查询行，供转换公开卡片时使用。
struct CatalogRow {
    douban_rating: Option<f64>,
    id: Uuid,
    is_private: bool,
    kind: String,
    name: String,
    year: Option<i32>,
    published_at: DateTime<FixedOffset>,
    poster_storage_key: Option<String>,
}

#[derive(Debug, FromQueryResult)]
// 承载电影详情查询行，供组装公开电影详情使用。
struct MovieRow {
    id: Uuid,
    is_private: bool,
    name: String,
    synopsis: String,
    screen_info: Option<Value>,
    year: Option<i32>,
    duration_seconds: Option<i32>,
    poster_storage_key: Option<String>,
    video_storage_key: Option<String>,
    subtitle_storage_key: Option<String>,
}

#[derive(Debug, FromQueryResult)]
// 承载剧集详情查询行，供组装公开剧集详情使用。
struct SeriesRow {
    id: Uuid,
    is_private: bool,
    name: String,
    synopsis: String,
    screen_info: Option<Value>,
    year: Option<i32>,
    poster_storage_key: Option<String>,
}

#[derive(Debug, FromQueryResult)]
// 承载单集查询行，供组装公开剧集详情使用。
struct EpisodeRow {
    season_id: Uuid,
    season_number: i32,
    season_name: Option<String>,
    id: Uuid,
    number: i32,
    name: String,
    duration_seconds: Option<i32>,
    video_storage_key: Option<String>,
    subtitle_storage_key: Option<String>,
}

// 承载题材查询行，供公开内容题材分组使用。
#[derive(FromQueryResult)]
struct GenreRow {
    content_id: Uuid,
    genre_id: Uuid,
    name: String,
}

#[derive(FromQueryResult)]
// 承载筛选面板题材行，供可见发布内容的 facets 响应使用。
struct FacetGenreRow {
    id: Uuid,
    name: String,
}

#[derive(FromQueryResult)]
// 承载筛选面板年份行，供去重并按降序输出年份。
struct FacetYearRow {
    year: i32,
}

// 承载已发布作品按访问范围分组的计数，供本地助手生成统计。
#[derive(FromQueryResult)]
struct PublishedCount {
    is_private: bool,
    total: i64,
}

// 在单个数据库语句中对指定范围的已发布作品计数，不读取片名。
pub(crate) async fn published_counts(
    db: &DatabaseConnection,
    kind: CatalogKind,
    allow_public: bool,
    allow_private: bool,
) -> Result<(u64, u64), DbErr> {
    let candidates = catalog_sources(CatalogSourceOptions {
        kind,
        allow_public,
        allow_private,
        pattern: None,
        year: None,
        genre_ids: &[],
        sort: CatalogSort::Recent,
        window: None,
    });
    let query = Query::select()
        .column(Alias::new("is_private"))
        .expr_as(Func::count(Expr::col(Asterisk)), Alias::new("total"))
        .from_subquery(candidates, Alias::new("published"))
        .group_by_col(Alias::new("is_private"))
        .to_owned();
    let mut public = 0;
    let mut private = 0;
    for row in query_models::<PublishedCount>(db, &query).await? {
        if row.is_private {
            private = row.total as u64;
        } else {
            public = row.total as u64;
        }
    }
    Ok((public, private))
}

// 在一致性快照中读取公开目录分页，供目录路由调用。
pub async fn list(
    db: &DatabaseConnection,
    filter: CatalogFilter,
    include_private: bool,
) -> Result<CatalogPage, DbErr> {
    // 计数、目录条目与题材必须共享快照，避免页面内的总数、卡片和标签彼此不一致。
    let transaction = db
        .begin_with_config(
            Some(IsolationLevel::RepeatableRead),
            Some(AccessMode::ReadOnly),
        )
        .await?;
    let page = list_on(&transaction, filter, include_private).await?;
    transaction.commit().await?;
    Ok(page)
}

// 在一致性快照中读取当前身份可见内容实际使用的题材和年份，供筛选面板调用。
pub async fn facets(
    db: &DatabaseConnection,
    include_private: bool,
) -> Result<CatalogFacets, DbErr> {
    // 题材和年份必须来自同一个快照，否则并发发布会产生无法组合的筛选项。
    let transaction = db
        .begin_with_config(
            Some(IsolationLevel::RepeatableRead),
            Some(AccessMode::ReadOnly),
        )
        .await?;
    let facets = facets_on(&transaction, include_private).await?;
    transaction.commit().await?;
    Ok(facets)
}

// 按当前身份可见性生成 facets，供只读事务内部复用。
async fn facets_on<C: ConnectionTrait>(
    db: &C,
    include_private: bool,
) -> Result<CatalogFacets, DbErr> {
    let genres = visible_genres(db, include_private).await?;
    let visible = Alias::new("visible");
    let years_query = Query::select()
        .distinct()
        .column((visible.clone(), Alias::new("year")))
        .from_subquery(
            catalog_sources(CatalogSourceOptions {
                kind: CatalogKind::All,
                allow_public: true,
                allow_private: include_private,
                pattern: None,
                year: None,
                genre_ids: &[],
                sort: CatalogSort::Recent,
                window: None,
            }),
            visible.clone(),
        )
        .and_where(Expr::col((visible.clone(), Alias::new("year"))).is_not_null())
        .order_by((visible, Alias::new("year")), Order::Desc)
        .to_owned();
    let years = query_models::<FacetYearRow>(db, &years_query)
        .await?
        .into_iter()
        .map(|row| row.year)
        .collect();
    Ok(CatalogFacets { genres, years })
}

// 查询当前身份可见作品实际使用的题材，供目录面板和助手名称筛选复用。
pub(crate) async fn visible_genres(
    db: &impl ConnectionTrait,
    include_private: bool,
) -> Result<Vec<PublicGenre>, DbErr> {
    let visible_genres = |kind| {
        let visible = Alias::new("visible");
        let mut query = Query::select();
        match kind {
            CatalogKind::Movie => {
                query
                    .expr_as(
                        Expr::col((movie_genre::Entity, movie_genre::Column::GenreId)),
                        Alias::new("genre_id"),
                    )
                    .from(movie_genre::Entity)
                    .join_subquery(
                        JoinType::InnerJoin,
                        published_source(CatalogKind::Movie, true, include_private),
                        visible.clone(),
                        Expr::col((movie_genre::Entity, movie_genre::Column::MovieId))
                            .equals((visible, Alias::new("id"))),
                    );
            }
            CatalogKind::Series => {
                query
                    .expr_as(
                        Expr::col((series_genre::Entity, series_genre::Column::GenreId)),
                        Alias::new("genre_id"),
                    )
                    .from(series_genre::Entity)
                    .join_subquery(
                        JoinType::InnerJoin,
                        published_source(CatalogKind::Series, true, include_private),
                        visible.clone(),
                        Expr::col((series_genre::Entity, series_genre::Column::SeriesId))
                            .equals((visible, Alias::new("id"))),
                    );
            }
            CatalogKind::All => unreachable!("visible_genres requires one content type"),
        }
        query.to_owned()
    };
    let mut used_genres = visible_genres(CatalogKind::Movie);
    used_genres.union(UnionType::Distinct, visible_genres(CatalogKind::Series));
    let used = Alias::new("used_genres");
    let genres_query = Query::select()
        .columns([
            (genre::Entity, genre::Column::Id),
            (genre::Entity, genre::Column::Name),
        ])
        .from(genre::Entity)
        .join_subquery(
            JoinType::InnerJoin,
            used_genres,
            used.clone(),
            Expr::col((genre::Entity, genre::Column::Id)).equals((used, Alias::new("genre_id"))),
        )
        .order_by((genre::Entity, genre::Column::SortOrder), Order::Asc)
        .order_by((genre::Entity, genre::Column::Id), Order::Asc)
        .to_owned();
    Ok(query_models::<FacetGenreRow>(db, &genres_query)
        .await?
        .into_iter()
        .map(|row| public_genre(row.id, row.name))
        .collect())
}

// 按筛选与可见性读取目录分页，供目录事务内查询调用。
async fn list_on<C: ConnectionTrait>(
    db: &C,
    filter: CatalogFilter,
    include_private: bool,
) -> Result<CatalogPage, DbErr> {
    let candidates = catalog_sources(CatalogSourceOptions {
        kind: filter.kind,
        allow_public: !filter.private_only,
        allow_private: include_private,
        pattern: filter.search_pattern.as_deref(),
        year: filter.year,
        genre_ids: &filter.genre_ids,
        sort: filter.sort,
        window: None,
    });
    let total = count_candidates(db, candidates).await?;
    let rows =
        query_models::<CatalogRow>(db, &catalog_items_query(&filter, include_private)).await?;
    let references = rows
        .iter()
        .map(|row| (row.kind.as_str(), row.id))
        .collect::<Vec<_>>();
    let mut genres = genres_for(db, &references).await?;
    let items = rows
        .into_iter()
        .map(|row| {
            let all_genres = genres
                .remove(&(row.kind.clone(), row.id))
                .unwrap_or_default();
            let genre_count = all_genres.len();
            CatalogCard {
                douban_rating: row.douban_rating,
                id: row.id.to_string(),
                is_private: row.is_private,
                kind: row.kind,
                name: row.name,
                year: row.year,
                poster_url: media_url(row.poster_storage_key, "poster"),
                published_at: published_at_string(row.published_at),
                genres: all_genres.into_iter().take(3).collect(),
                genre_count,
            }
        })
        .collect();
    Ok(CatalogPage {
        page: filter.page,
        size: filter.size,
        total,
        items,
    })
}

// 统计传入的完整候选集合，供公开目录和助手的只读事务复用。
pub(super) async fn count_candidates(
    db: &impl ConnectionTrait,
    candidates: SelectStatement,
) -> Result<u64, DbErr> {
    let count = Query::select()
        .expr_as(Func::count(Expr::col(Asterisk)), Alias::new("total"))
        .from_subquery(candidates, Alias::new("published"))
        .to_owned();
    let total_row = db
        .query_one(db.get_database_backend().build(&count))
        .await?
        .ok_or_else(|| DbErr::Custom("catalog count returned no row".into()))?;
    u64::try_from(total_row.try_get::<i64>("", "total")?)
        .map_err(|_| DbErr::Custom("catalog count was negative".into()))
}

// 在一致性快照中读取公开电影详情，供电影详情路由调用。
pub async fn movie_detail(
    db: &DatabaseConnection,
    id: Uuid,
    include_private: bool,
) -> Result<Option<MovieDetail>, DbErr> {
    // 详情主体、媒体 URL 与题材需在同一快照中读取，防止并发归档后返回半旧数据。
    let transaction = db
        .begin_with_config(
            Some(IsolationLevel::RepeatableRead),
            Some(AccessMode::ReadOnly),
        )
        .await?;
    let detail = movie_detail_on(&transaction, id, include_private).await?;
    transaction.commit().await?;
    Ok(detail)
}

// 按可见性读取电影及题材，供电影详情事务内查询调用。
async fn movie_detail_on<C: ConnectionTrait>(
    db: &C,
    id: Uuid,
    include_private: bool,
) -> Result<Option<MovieDetail>, DbErr> {
    let query = detail_query(CatalogKind::Movie, id, include_private);
    let Some(row) = MovieRow::find_by_statement(db.get_database_backend().build(&query))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let mut genres = genres_for(db, &[("movie", id)]).await?;
    Ok(Some(MovieDetail {
        id: row.id.to_string(),
        is_private: row.is_private,
        kind: "movie",
        name: row.name,
        synopsis: row.synopsis,
        screen_info: screen_info::decode(row.screen_info)?,
        year: row.year,
        duration_seconds: row.duration_seconds,
        poster_url: media_url(row.poster_storage_key, "poster"),
        video_url: media_url(row.video_storage_key, "video"),
        subtitle_url: media_url(row.subtitle_storage_key, "subtitle"),
        genres: genres.remove(&("movie".into(), id)).unwrap_or_default(),
    }))
}

// 在一致性快照中读取公开剧集详情，供剧集详情路由调用。
pub async fn series_detail(
    db: &DatabaseConnection,
    id: Uuid,
    include_private: bool,
) -> Result<Option<SeriesDetail>, DbErr> {
    // 剧集详情、题材和可见单集必须共享快照，保证季集树与父级可见性一致。
    let transaction = db
        .begin_with_config(
            Some(IsolationLevel::RepeatableRead),
            Some(AccessMode::ReadOnly),
        )
        .await?;
    let detail = series_detail_on(&transaction, id, include_private).await?;
    transaction.commit().await?;
    Ok(detail)
}

// 按可见性读取剧集、季和单集，供剧集详情事务内查询调用。
async fn series_detail_on<C: ConnectionTrait>(
    db: &C,
    id: Uuid,
    include_private: bool,
) -> Result<Option<SeriesDetail>, DbErr> {
    let query = detail_query(CatalogKind::Series, id, include_private);
    let Some(row) = SeriesRow::find_by_statement(db.get_database_backend().build(&query))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let mut genres = genres_for(db, &[("series", id)]).await?;
    let episode_rows = query_models::<EpisodeRow>(db, &episode_query(id)).await?;
    let mut seasons = Vec::<PublicSeason>::new();
    for episode in episode_rows {
        if seasons
            .last()
            .is_none_or(|season| season.id != episode.season_id.to_string())
        {
            seasons.push(PublicSeason {
                id: episode.season_id.to_string(),
                number: episode.season_number,
                name: episode.season_name,
                episodes: Vec::new(),
            });
        }
        seasons.last_mut().unwrap().episodes.push(PublicEpisode {
            id: episode.id.to_string(),
            number: episode.number,
            name: episode.name,
            duration_seconds: episode.duration_seconds,
            video_url: media_url(episode.video_storage_key, "video"),
            subtitle_url: media_url(episode.subtitle_storage_key, "subtitle"),
        });
    }
    Ok(Some(SeriesDetail {
        id: row.id.to_string(),
        is_private: row.is_private,
        kind: "series",
        name: row.name,
        synopsis: row.synopsis,
        screen_info: screen_info::decode(row.screen_info)?,
        year: row.year,
        poster_url: media_url(row.poster_storage_key, "poster"),
        genres: genres.remove(&("series".into(), id)).unwrap_or_default(),
        seasons,
    }))
}

// 执行 SeaQuery 生成的语句并映射投影结果，供目录内部读取使用。
pub(super) async fn query_models<T: FromQueryResult>(
    db: &impl ConnectionTrait,
    query: &SelectStatement,
) -> Result<Vec<T>, DbErr> {
    T::find_by_statement(db.get_database_backend().build(query))
        .all(db)
        .await
}

// 为当前页或详情批量读取题材，避免逐条卡片查询。
pub(super) async fn genres_for(
    db: &impl ConnectionTrait,
    references: &[(&str, Uuid)],
) -> Result<HashMap<(String, Uuid), Vec<PublicGenre>>, DbErr> {
    let mut result = HashMap::<(String, Uuid), Vec<PublicGenre>>::new();
    for kind in ["movie", "series"] {
        let ids = references
            .iter()
            .filter(|(content_kind, _)| *content_kind == kind)
            .map(|(_, id)| *id)
            .collect::<Vec<_>>();
        if ids.is_empty() {
            continue;
        }
        let mut query = Query::select();
        match kind {
            "movie" => query
                .expr_as(
                    Expr::col((movie_genre::Entity, movie_genre::Column::MovieId)),
                    Alias::new("content_id"),
                )
                .from(movie_genre::Entity)
                .join(
                    JoinType::InnerJoin,
                    genre::Entity,
                    Expr::col((genre::Entity, genre::Column::Id))
                        .equals((movie_genre::Entity, movie_genre::Column::GenreId)),
                )
                .and_where(
                    Expr::col((movie_genre::Entity, movie_genre::Column::MovieId)).is_in(ids),
                ),
            _ => query
                .expr_as(
                    Expr::col((series_genre::Entity, series_genre::Column::SeriesId)),
                    Alias::new("content_id"),
                )
                .from(series_genre::Entity)
                .join(
                    JoinType::InnerJoin,
                    genre::Entity,
                    Expr::col((genre::Entity, genre::Column::Id))
                        .equals((series_genre::Entity, series_genre::Column::GenreId)),
                )
                .and_where(
                    Expr::col((series_genre::Entity, series_genre::Column::SeriesId)).is_in(ids),
                ),
        };
        query
            .expr_as(
                Expr::col((genre::Entity, genre::Column::Id)),
                Alias::new("genre_id"),
            )
            .column((genre::Entity, genre::Column::Name))
            .order_by((genre::Entity, genre::Column::SortOrder), Order::Asc)
            .order_by((genre::Entity, genre::Column::Id), Order::Asc);
        for row in query_models::<GenreRow>(db, &query).await? {
            result
                .entry((kind.to_owned(), row.content_id))
                .or_default()
                .push(public_genre(row.genre_id, row.name));
        }
    }
    Ok(result)
}
