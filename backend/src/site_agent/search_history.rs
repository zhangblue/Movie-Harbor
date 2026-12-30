//! 验证个人搜索锚点并按历史位置恢复站内卡片。

use super::{History, HistoryDates, Owner, agent_turn, search::SearchCriteria};
use crate::catalog::{
    agent_search::{
        self, AgentCatalogCard, AgentCatalogPage, AgentContentRef, AgentPlaybackTarget,
    },
    dto::{CatalogKind, PublicGenre},
};
use axum::http::StatusCode;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

use super::search::MAX_PAGE;

pub(super) const INVALID_ANCHOR: &str = "这批搜索结果已不可用，请重新搜索。";

/// 保存查询发生时的有序作品引用和规范化条件，供历史和标签页追问恢复。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchSnapshotV1 {
    version: u8,
    pub(super) criteria: SearchCriteria,
    pub(super) page: u64,
    total: u64,
    pub(super) refs: Vec<AgentContentRef>,
}

impl SearchSnapshotV1 {
    // 目录批次成功后保存当前查询的完整引用顺序，不保存卡片内容。
    pub(super) fn from_page(criteria: SearchCriteria, page: &AgentCatalogPage) -> Self {
        Self {
            version: 1,
            criteria,
            page: page.page,
            total: page.total,
            refs: page.items.iter().map(|card| card.content).collect(),
        }
    }

    // 仅接受已知且一致的快照，并在查库前限制恢复批次大小。
    fn parse(value: Value) -> Option<Self> {
        let snapshot: Self = serde_json::from_value(value).ok()?;
        if snapshot.version != 1
            || !(1..=MAX_PAGE).contains(&snapshot.page)
            || !snapshot.criteria.is_valid()
        {
            return None;
        }
        let remaining = snapshot
            .total
            .saturating_sub((snapshot.page - 1) * snapshot.criteria.size);
        if snapshot.refs.len() as u64 != remaining.min(snapshot.criteria.size)
            || (snapshot.page > 1 && remaining == 0)
        {
            return None;
        }
        let kind = snapshot.criteria.effective_kind();
        let mut unique = HashSet::new();
        snapshot
            .refs
            .iter()
            .all(|reference| {
                let (is_expected_kind, id) = match reference {
                    AgentContentRef::Movie(id) => (kind != CatalogKind::Series, id),
                    AgentContentRef::Series(id) => (kind != CatalogKind::Movie, id),
                };
                is_expected_kind && !id.is_nil() && unique.insert(*reference)
            })
            .then_some(snapshot)
    }

    // 判断返回批次当时是否还有后续结果，翻批时继续重新查询。
    pub(super) fn has_more(&self) -> bool {
        self.page < MAX_PAGE && self.page * self.criteria.size < self.total
    }
}

/// 承载待保存的搜索批次，轮次表写入成功后才能转换为浏览器结果。
pub(super) struct PendingSearch {
    pub(super) snapshot: SearchSnapshotV1,
    pub(super) cards: Vec<AgentCatalogCard>,
}

impl PendingSearch {
    // 将新轮次标识和原始目录卡片一起绑定到返回的搜索结果。
    pub(super) fn into_result(self, id: i64) -> SearchResult {
        SearchResult::new(
            &self.snapshot,
            id,
            self.cards.into_iter().map(Some).collect(),
        )
    }
}

/// 浏览器的搜索结果视图；空卡片保留当时序号，供用户继续使用有效项。
#[derive(Serialize)]
pub(super) struct SearchResult {
    turn_id: String,
    summary: String,
    page: u64,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    has_more: bool,
    cards: Vec<Option<SearchCard>>,
}

/// 筛选卡片仅返回站内展示字段和受控站内播放器目标。
#[derive(Serialize)]
struct SearchCard {
    name: String,
    synopsis: String,
    is_private: bool,
    year: Option<i32>,
    duration_seconds: Option<i32>,
    poster_url: Option<String>,
    genres: Vec<PublicGenre>,
    playback: AgentPlaybackTarget,
}

impl From<AgentCatalogCard> for SearchCard {
    // 各批次只展示简短简介，完整介绍由详情和按序号回查提供。
    fn from(card: AgentCatalogCard) -> Self {
        let mut chars = card.synopsis.trim().chars();
        let mut synopsis = chars.by_ref().take(240).collect::<String>();
        if chars.next().is_some() {
            synopsis.push('…');
        }
        Self {
            name: card.name,
            synopsis,
            is_private: card.is_private,
            year: card.year,
            duration_seconds: card.duration_seconds,
            poster_url: card.poster_url,
            genres: card.genres,
            playback: card.playback,
        }
    }
}

impl SearchResult {
    // 从新批次或恢复的卡片生成同一响应结构；失效项只保留位置并隐藏快照总数。
    fn new(snapshot: &SearchSnapshotV1, id: i64, cards: Vec<Option<AgentCatalogCard>>) -> Self {
        let all_available = cards.iter().all(Option::is_some);
        Self {
            turn_id: id.to_string(),
            summary: snapshot.criteria.summary(),
            page: snapshot.page,
            size: snapshot.criteria.size,
            total: all_available.then_some(snapshot.total),
            has_more: snapshot.has_more(),
            cards: cards
                .into_iter()
                .map(|card| card.map(SearchCard::from))
                .collect(),
        }
    }
}

/// 使用客户端的可选字符串轮次查找所属账号的快照；空输入仅用于首屏恢复。
pub(super) async fn load_anchor(
    db: &DatabaseConnection,
    owner: Owner,
    reference: Option<&str>,
) -> Result<Option<(i64, SearchSnapshotV1)>, StatusCode> {
    use agent_turn::Column;

    let query = HistoryDates::default()
        .filter(agent_turn::Entity::find(), Some(owner))
        .filter(Column::SearchSnapshot.is_not_null())
        .select_only()
        .columns([Column::Id, Column::SearchSnapshot]);
    if let Some(reference) = reference {
        let Ok(id) = reference.parse::<i64>() else {
            return Ok(None);
        };
        if id <= 0 || id.to_string() != reference {
            return Ok(None);
        }
        // 显式无效轮次和其他账号轮次统一表现为缺失，禁止切换到最新轮次。
        let row = query
            .filter(Column::Id.eq(id))
            .into_tuple::<(i64, Value)>()
            .one(db)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        return Ok(row.and_then(|(id, value)| Some((id, SearchSnapshotV1::parse(value)?))));
    }

    // 默认恢复只使用可理解的快照。按游标分批读取，防止无效记录遮盖有效锚点。
    let query = query.order_by_desc(Column::Id).limit(20);
    let mut before = None;
    loop {
        let mut page = query.clone();
        if let Some(id) = before {
            page = page.filter(Column::Id.lt(id));
        }
        let rows = page
            .into_tuple::<(i64, Value)>()
            .all(db)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        before = rows.last().map(|(id, _)| *id);
        for (id, value) in rows {
            if let Some(snapshot) = SearchSnapshotV1::parse(value) {
                return Ok(Some((id, snapshot)));
            }
        }
        if before.is_none() {
            return Ok(None);
        }
    }
}

/// 在个人历史加载时一次回查该页和首屏锚点的引用，管理员审阅不调用此流程。
pub(super) async fn restore_history(
    db: &DatabaseConnection,
    owner: Owner,
    page: &mut History,
    is_first_page: bool,
    requested_anchor: Option<&str>,
) -> Result<(), StatusCode> {
    let active = if is_first_page {
        let active = load_anchor(db, owner, requested_anchor).await?;
        if active.is_none() && requested_anchor.is_some() {
            page.search_notice = Some(INVALID_ANCHOR);
        }
        active
    } else {
        None
    };

    let snapshots = page
        .items
        .iter_mut()
        .filter_map(|turn| {
            let snapshot = SearchSnapshotV1::parse(turn.search_snapshot.take()?)?;
            Some((turn, snapshot))
        })
        .collect::<Vec<_>>();
    let ids = snapshots
        .iter()
        .map(|(_, snapshot)| snapshot)
        .chain(active.as_ref().map(|(_, snapshot)| snapshot))
        .flat_map(|snapshot| snapshot.refs.iter().copied())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    // 每次恢复重新校验当前发布和媒体播放资格，查不到的历史位置仍保留。
    let cards = agent_search::rehydrate(db, &ids, true)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let by_id = ids.into_iter().zip(cards).collect::<HashMap<_, _>>();
    let restore = |id, snapshot: &SearchSnapshotV1| {
        SearchResult::new(
            snapshot,
            id,
            snapshot
                .refs
                .iter()
                .map(|reference| by_id[reference].clone())
                .collect(),
        )
    };
    for (turn, snapshot) in snapshots {
        turn.search = Some(restore(turn.turn_id, &snapshot));
    }
    page.active_search = active.map(|(id, snapshot)| restore(id, &snapshot));
    Ok(())
}
