//! 把本地追问和模型动作合并为经校验的搜索，并从目录生成批次或详情。

use super::{
    ChatReply, ContentKind, InvalidTool, ListContent, append_metadata, content_label, local_reply,
};
use crate::{
    catalog::{
        self,
        agent_search::{AgentCatalogFilter, AgentContentRef, AgentGenreMatch, AgentVisibility},
        dto::{CatalogKind, CatalogSort},
    },
    entities::genre,
};
use axum::http::StatusCode;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

use super::search_history::{PendingSearch, SearchSnapshotV1};

pub(super) const MAX_BATCH: u64 = 10;
pub(super) const DEFAULT_BATCH: u64 = 5;
pub(super) const MAX_MINUTES: i32 = i32::MAX / 60;
pub(super) const MAX_PAGE: u64 = 1_000_000;
const NO_ANCHOR: &str = "请先搜索影片，再翻页或引用搜索结果。";
const CLARIFY: &str = "请说明要重新搜索，还是修改上一批的筛选条件。";

/// 模型和本地识别都只能请求这些动作，页码和内容标识由服务器控制。
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum SearchAction {
    Start {
        #[serde(default)]
        patch: SearchPatch,
    },
    Refine {
        patch: SearchPatch,
    },
    Next {},
    Detail {
        position: u64,
    },
    Clarify {},
}

/// 区分未提及字段、明确取消字段以及替换字段的值。
#[derive(Default)]
enum Change<T> {
    #[default]
    Keep,
    Clear,
    Set(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Change<T> {
    // 仅当 JSON 包含该属性时调用；null 表示清除，省略由 Default 负责保留。
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(deserializer)? {
            Some(value) => Self::Set(value),
            None => Self::Clear,
        })
    }
}

impl<T> Change<T> {
    // 在补丁合并时应用到可空条件。
    fn apply(self, target: &mut Option<T>) {
        match self {
            Self::Keep => {}
            Self::Clear => *target = None,
            Self::Set(value) => *target = Some(value),
        }
    }

    // 在补丁合并时将清除映射为该条件的初始值。
    fn apply_default(self, target: &mut T, default: T) {
        match self {
            Self::Keep => {}
            Self::Clear => *target = default,
            Self::Set(value) => *target = value,
        }
    }

    // 在操作目录前校验并规范化补丁里实际提供的值。
    fn validate(&mut self, check: impl FnOnce(&mut T) -> bool) -> Result<(), InvalidTool> {
        if let Self::Set(value) = self
            && !check(value)
        {
            return Err(InvalidTool);
        }
        Ok(())
    }
}

/// 承载模型可变更的查询条件；未知字段在反序列化阶段被拒绝。
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchPatch {
    kind: Change<CatalogKind>,
    keyword: Change<String>,
    genres: Change<Vec<String>>,
    genre_match: Change<AgentGenreMatch>,
    year_min: Change<i32>,
    year_max: Change<i32>,
    min_duration_minutes: Change<i32>,
    max_duration_minutes: Change<i32>,
    visibility: Change<AgentVisibility>,
    sort: Change<CatalogSort>,
    size: Change<u64>,
}

/// 保存已按本地题材名称解析得到的筛选引用和展示文字。
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SearchGenre {
    id: Uuid,
    name: String,
}

/// 保留请求选择的类型；有效的隐含电影类型在计算摘要和执行目录查询时派生。
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchCriteria {
    kind: CatalogKind,
    keyword: Option<String>,
    genres: Vec<SearchGenre>,
    genre_match: AgentGenreMatch,
    year_min: Option<i32>,
    year_max: Option<i32>,
    min_duration_minutes: Option<i32>,
    max_duration_minutes: Option<i32>,
    visibility: AgentVisibility,
    sort: CatalogSort,
    pub(super) size: u64,
}

impl Default for SearchCriteria {
    // 独立搜索开始时构造与目录默认值一致的条件。
    fn default() -> Self {
        Self {
            kind: CatalogKind::All,
            keyword: None,
            genres: Vec::new(),
            genre_match: AgentGenreMatch::Any,
            year_min: None,
            year_max: None,
            min_duration_minutes: None,
            max_duration_minutes: None,
            visibility: AgentVisibility::All,
            sort: CatalogSort::Recent,
            size: DEFAULT_BATCH,
        }
    }
}

/// 只允许模型接收理解数值追问所需的条件，初始化时从经过账号校验的锚点取得。
#[derive(Serialize)]
pub(super) struct ModelContext {
    kind: CatalogKind,
    year_min: Option<i32>,
    year_max: Option<i32>,
    min_duration_minutes: Option<i32>,
    max_duration_minutes: Option<i32>,
    size: u64,
}

impl SearchCriteria {
    // 产生明确列举字段的出站上下文，不序列化完整筛选条件。
    pub(super) fn model_context(&self) -> ModelContext {
        ModelContext {
            kind: self.kind,
            year_min: self.year_min,
            year_max: self.year_max,
            min_duration_minutes: self.min_duration_minutes,
            max_duration_minutes: self.max_duration_minutes,
            size: self.size,
        }
    }

    // 合并后及恢复快照时检查数值边界与互斥条件。
    pub(super) fn conflict(&self) -> Option<&'static str> {
        if self.kind == CatalogKind::Series && self.has_duration() {
            return Some("剧集不支持时长筛选，请改查电影或清除时长条件。");
        }
        if self.year_min.zip(self.year_max).is_some_and(|(a, b)| a > b)
            || self
                .min_duration_minutes
                .zip(self.max_duration_minutes)
                .is_some_and(|(a, b)| a > b)
        {
            return Some("筛选下限不能超过上限，请调整年份或时长。");
        }
        None
    }

    // 锚点加载时检查完整条件，防止未知快照形状进入目录查询。
    pub(super) fn is_valid(&self) -> bool {
        self.conflict().is_none()
            && (1..=MAX_BATCH).contains(&self.size)
            && self.keyword.as_deref().is_none_or(valid_text)
            && valid_bound(self.year_min, 9999)
            && valid_bound(self.year_max, 9999)
            && valid_bound(self.min_duration_minutes, MAX_MINUTES)
            && valid_bound(self.max_duration_minutes, MAX_MINUTES)
            && self.genres.len() <= 20
            && self
                .genres
                .iter()
                .all(|genre| !genre.id.is_nil() && valid_text(&genre.name))
            && self
                .genres
                .iter()
                .map(|genre| genre.id)
                .collect::<HashSet<_>>()
                .len()
                == self.genres.len()
    }

    // 转换页内结果要求的类型，供批次查询和历史验证共享。
    pub(super) fn effective_kind(&self) -> CatalogKind {
        if self.kind == CatalogKind::All && self.has_duration() {
            CatalogKind::Movie
        } else {
            self.kind
        }
    }

    // 判断是否存在时长条件，供搜索类型推导与冲突提示使用。
    fn has_duration(&self) -> bool {
        self.min_duration_minutes.is_some() || self.max_duration_minutes.is_some()
    }

    // 在返回批次前以自然语言展示真实生效的筛选。
    pub(super) fn summary(&self) -> String {
        let mut parts = vec![
            match (self.kind, self.effective_kind()) {
                (CatalogKind::All, CatalogKind::Movie) => "电影（按时长筛选）",
                (_, CatalogKind::All) => "电影与剧集",
                (_, CatalogKind::Movie) => "电影",
                (_, CatalogKind::Series) => "剧集",
            }
            .to_owned(),
            match self.visibility {
                AgentVisibility::All => "全部可见",
                AgentVisibility::Public => "仅公开",
                AgentVisibility::Private => "仅私密",
            }
            .to_owned(),
        ];
        if let Some(keyword) = &self.keyword {
            parts.push(format!("关键词「{keyword}」"));
        }
        if !self.genres.is_empty() {
            let names = self
                .genres
                .iter()
                .map(|genre| genre.name.as_str())
                .collect::<Vec<_>>();
            parts.push(format!(
                "题材 {}",
                names.join(match self.genre_match {
                    AgentGenreMatch::Any => " 或 ",
                    AgentGenreMatch::All => " 和 ",
                })
            ));
        }
        if let Some(years) = describe_range(self.year_min, self.year_max, "年") {
            parts.push(years);
        }
        if let Some(minutes) =
            describe_range(self.min_duration_minutes, self.max_duration_minutes, "分钟")
        {
            parts.push(format!("时长{minutes}"));
        }
        parts.push(
            match self.sort {
                CatalogSort::Recent => "最近发布",
                CatalogSort::YearAsc => "年份从早到晚",
                CatalogSort::YearDesc => "年份从晚到早",
                CatalogSort::NameAsc => "按名称排序",
            }
            .to_owned(),
        );
        parts.join(" · ")
    }

    // 执行新批次时把本地解析后的题材 ID 与约束传给目录。
    fn catalog_filter(&self, page: u64) -> AgentCatalogFilter {
        AgentCatalogFilter {
            kind: self.effective_kind(),
            keyword: self.keyword.clone(),
            genre_ids: self.genres.iter().map(|genre| genre.id).collect(),
            genre_match: self.genre_match,
            year_min: self.year_min,
            year_max: self.year_max,
            min_duration_minutes: self.min_duration_minutes,
            max_duration_minutes: self.max_duration_minutes,
            visibility: self.visibility,
            sort: self.sort,
            page,
            size: self.size,
        }
    }
}

/// 在验证模型参数或快照条件时，文本须有界且不包含控制字符。
fn valid_text(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= 120 && !value.chars().any(char::is_control)
}

/// 在处理数量条件时允许缺省，存在的值必须落在有效正数区间。
fn valid_bound(value: Option<i32>, max: i32) -> bool {
    value.is_none_or(|value| (1..=max).contains(&value))
}

/// 在展示筛选摘要时格式化闭区间或单边条件。
fn describe_range(min: Option<i32>, max: Option<i32>, unit: &str) -> Option<String> {
    Some(match (min, max) {
        (Some(min), Some(max)) if min == max => format!("{min}{unit}"),
        (Some(min), Some(max)) => format!("{min} 至 {max} {unit}"),
        (Some(min), None) => format!("至少 {min} {unit}"),
        (None, Some(max)) => format!("最多 {max} {unit}"),
        (None, None) => return None,
    })
}

/// 在模型响应进入动作调度前校验字段类型与独立数值边界。
pub(super) fn parse(arguments: &str) -> Result<SearchAction, InvalidTool> {
    let mut action = serde_json::from_str(arguments).map_err(|_| InvalidTool)?;
    match &mut action {
        SearchAction::Start { patch } | SearchAction::Refine { patch } => {
            patch.keyword.validate(|value| {
                *value = value.trim().to_owned();
                valid_text(value)
            })?;
            patch.genres.validate(|values| {
                values.len() <= 20
                    && values.iter_mut().all(|value| {
                        *value = value.trim().to_owned();
                        valid_text(value)
                    })
            })?;
            patch
                .year_min
                .validate(|value| valid_bound(Some(*value), 9999))?;
            patch
                .year_max
                .validate(|value| valid_bound(Some(*value), 9999))?;
            patch
                .min_duration_minutes
                .validate(|value| valid_bound(Some(*value), MAX_MINUTES))?;
            patch
                .max_duration_minutes
                .validate(|value| valid_bound(Some(*value), MAX_MINUTES))?;
            patch.size.validate(|value| *value > 0)?;
        }
        SearchAction::Detail { position: 0 } => return Err(InvalidTool),
        _ => {}
    }
    Ok(action)
}

/// 检查短句是否精确表达了翻批、序号详情或无需模型的清除操作。
pub(super) fn local_action(prompt: &str) -> Option<SearchAction> {
    let compact: String = prompt
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let request = compact.trim_end_matches(['。', '？', '?', '！', '!']);
    let request = request.strip_prefix("请").unwrap_or(request);
    let request = ["帮我", "给我"]
        .iter()
        .find_map(|prefix| request.strip_prefix(prefix))
        .unwrap_or(request);
    let request = request.strip_suffix('吧').unwrap_or(request);
    match request {
        "再来一些" | "再来一批" | "下一批" | "下一页" | "看下一页" | "继续找" | "继续看"
        | "换一批" | "还有吗" => {
            return Some(SearchAction::Next {});
        }
        "去掉题材" | "清除题材" | "题材不限" => {
            return Some(SearchAction::Refine {
                patch: SearchPatch {
                    genres: Change::Clear,
                    genre_match: Change::Clear,
                    ..Default::default()
                },
            });
        }
        "时长不限" | "去掉时长" | "清除时长" => {
            return Some(SearchAction::Refine {
                patch: SearchPatch {
                    min_duration_minutes: Change::Clear,
                    max_duration_minutes: Change::Clear,
                    ..Default::default()
                },
            });
        }
        _ => {}
    }
    let request = ["介绍一下", "说说", "看看", "查看"]
        .iter()
        .find_map(|prefix| request.strip_prefix(prefix))
        .unwrap_or(request);
    let (number, detail) = request
        .strip_prefix('第')?
        .split_once(['部', '个', '项', '条'])?;
    if !matches!(
        detail,
        "" | "讲什么"
            | "讲了什么"
            | "讲的什么"
            | "什么剧情"
            | "说什么"
            | "是什么"
            | "的简介"
            | "详情"
            | "的详情"
            | "介绍一下"
            | "的介绍"
    ) {
        return None;
    }
    Some(SearchAction::Detail {
        position: parse_position(number)?,
    })
}

/// 解析十进制和常见中文序号；有效范围由查询当时的卡片数量决定。
fn parse_position(number: &str) -> Option<u64> {
    let digit = |text| {
        if text == "两" {
            return Some(2);
        }
        ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"]
            .iter()
            .position(|digit| *digit == text)
            .map(|position| position as u64)
    };
    number.parse().ok().or_else(|| {
        if let Some((tens, units)) = number.split_once('十') {
            let tens = if tens.is_empty() { 1 } else { digit(tens)? };
            let units = if units.is_empty() { 0 } else { digit(units)? };
            Some(tens * 10 + units)
        } else {
            digit(number)
        }
    })
}

/// 已解析的补丁只能合并到选定锚点或独立的初始条件，题材标识由本地解析。
async fn apply_patch(
    db: &DatabaseConnection,
    mut criteria: SearchCriteria,
    patch: SearchPatch,
) -> Result<Result<(SearchCriteria, bool), &'static str>, StatusCode> {
    let capped = matches!(patch.size, Change::Set(size) if size > MAX_BATCH);
    patch
        .kind
        .apply_default(&mut criteria.kind, CatalogKind::All);
    patch.keyword.apply(&mut criteria.keyword);
    // 新题材组默认按任一匹配；只改年份等其他字段时保留原题材匹配方式。
    if !matches!(patch.genres, Change::Keep) {
        criteria.genre_match = AgentGenreMatch::Any;
    }
    patch
        .genre_match
        .apply_default(&mut criteria.genre_match, AgentGenreMatch::Any);
    patch.year_min.apply(&mut criteria.year_min);
    patch.year_max.apply(&mut criteria.year_max);
    patch
        .min_duration_minutes
        .apply(&mut criteria.min_duration_minutes);
    patch
        .max_duration_minutes
        .apply(&mut criteria.max_duration_minutes);
    patch
        .visibility
        .apply_default(&mut criteria.visibility, AgentVisibility::All);
    patch
        .sort
        .apply_default(&mut criteria.sort, CatalogSort::Recent);
    patch.size.apply_default(&mut criteria.size, DEFAULT_BATCH);
    criteria.size = criteria.size.min(MAX_BATCH);
    if let Some(message) = criteria.conflict() {
        return Ok(Err(message));
    }
    match patch.genres {
        Change::Keep => {}
        Change::Clear => criteria.genres.clear(),
        Change::Set(names) if names.is_empty() => criteria.genres.clear(),
        Change::Set(names) => {
            criteria.genres = match resolve_genres(db, names).await? {
                Ok(genres) => genres,
                Err(message) => return Ok(Err(message)),
            };
        }
    }
    Ok(Ok((criteria, capped)))
}

/// 按精确名称优先解析可用题材，折叠后无法唯一定位时提示用户提供名称。
async fn resolve_genres(
    db: &DatabaseConnection,
    names: Vec<String>,
) -> Result<Result<Vec<SearchGenre>, &'static str>, StatusCode> {
    let enabled = genre::Entity::find()
        .filter(genre::Column::Enabled.eq(true))
        .all(db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut available = enabled
        .into_iter()
        .map(|genre| SearchGenre {
            id: genre.id,
            name: genre.name,
        })
        .collect::<Vec<_>>();
    // 只有启用项无法精确命中时，才需查可见目录以纳入仍在使用的停用项。
    if names
        .iter()
        .any(|name| !available.iter().any(|genre| genre.name == *name))
    {
        let enabled_ids = available
            .iter()
            .map(|genre| genre.id)
            .collect::<HashSet<_>>();
        available.extend(
            catalog::query::visible_genres(db, true)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .into_iter()
                .filter_map(|genre| {
                    let id = genre.id.parse().ok()?;
                    (!enabled_ids.contains(&id)).then_some(SearchGenre {
                        id,
                        name: genre.name,
                    })
                }),
        );
    }
    let mut found = HashSet::new();
    let mut resolved = Vec::new();
    for name in names {
        let genre = if let Some(exact) = available.iter().find(|genre| genre.name == name) {
            exact
        } else {
            let folded = name.to_lowercase();
            let mut matches = available
                .iter()
                .filter(|genre| genre.name.to_lowercase() == folded);
            let Some(first) = matches.next() else {
                return Ok(Err("片库没有这个题材，请提供明确的站内题材。"));
            };
            if matches.next().is_some() {
                return Ok(Err("有多个题材匹配，请提供题材的完整名称和大小写。"));
            }
            first
        };
        if found.insert(genre.id) {
            resolved.push(genre.clone());
        }
    }
    Ok(Ok(resolved))
}

/// 依据已经验证账号归属的锚点执行动作；只有成功查出新批次才返回快照。
pub(super) async fn execute(
    db: &DatabaseConnection,
    action: SearchAction,
    anchor: Option<&SearchSnapshotV1>,
) -> Result<ChatReply, StatusCode> {
    match (action, anchor) {
        (SearchAction::Start { patch }, _) => {
            search_with_patch(db, SearchCriteria::default(), patch).await
        }
        (SearchAction::Clarify {}, _) => Ok(search_message(CLARIFY)),
        (_, None) => Ok(search_message(NO_ANCHOR)),
        (SearchAction::Refine { patch }, Some(anchor)) => {
            search_with_patch(db, anchor.criteria.clone(), patch).await
        }
        (SearchAction::Next {}, Some(anchor)) if anchor.page < MAX_PAGE => {
            // 快照的末批状态可能已过时，主动翻批按当前目录重新计算；新批为空时保留锚点。
            query_batch(db, anchor.criteria.clone(), anchor.page + 1, false).await
        }
        (SearchAction::Next {}, Some(_)) => Ok(search_message("已到最后一批。")),
        (SearchAction::Detail { position }, Some(anchor)) => {
            ordinal_detail(db, &anchor.refs, position).await
        }
    }
}

/// 将明确请求的片单独立起批，沿用相同的搜索快照和后续翻页。
pub(super) async fn list(
    db: &DatabaseConnection,
    input: ListContent,
) -> Result<ChatReply, StatusCode> {
    let requested_size = input.size.unwrap_or(DEFAULT_BATCH);
    let criteria = SearchCriteria {
        kind: input
            .kind
            .map_or(CatalogKind::All, ContentKind::catalog_kind),
        visibility: if input.private_only {
            AgentVisibility::Private
        } else {
            AgentVisibility::All
        },
        size: requested_size.min(MAX_BATCH),
        ..Default::default()
    };
    query_batch(
        db,
        criteria,
        input.page.unwrap_or(1),
        requested_size > MAX_BATCH,
    )
    .await
}

/// 开始或修改筛选时先解析补丁，只有有效组合才查询首批。
async fn search_with_patch(
    db: &DatabaseConnection,
    criteria: SearchCriteria,
    patch: SearchPatch,
) -> Result<ChatReply, StatusCode> {
    let (criteria, capped) = match apply_patch(db, criteria, patch).await? {
        Ok(updated) => updated,
        Err(message) => return Ok(search_message(message)),
    };
    query_batch(db, criteria, 1, capped).await
}

/// 查询一次目录并构造可恢复批次。超量提示独立于结果是否为空。
async fn query_batch(
    db: &DatabaseConnection,
    criteria: SearchCriteria,
    page: u64,
    capped: bool,
) -> Result<ChatReply, StatusCode> {
    // 两种已登录账号共用有效发布目录。空首批可继续修改，空后续批保留已有锚点。
    let batch = catalog::agent_search::search(db, &criteria.catalog_filter(page), true)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut reply = if page > 1 && batch.items.is_empty() {
        search_message("已到最后一批。")
    } else {
        let message = if batch.items.is_empty() {
            "没有符合条件的可播放影片，可以继续修改筛选。"
        } else {
            "已找到符合条件的影片。"
        };
        ChatReply {
            pending_search: Some(PendingSearch {
                snapshot: SearchSnapshotV1::from_page(criteria, &batch),
                cards: batch.items,
            }),
            ..search_message(message)
        }
    };
    if capped {
        reply.reply.push_str("每批最多显示 10 部。");
        if reply
            .pending_search
            .as_ref()
            .is_some_and(|search| search.snapshot.has_more())
        {
            reply.reply.push_str("可以继续翻页。");
        }
    }
    Ok(reply)
}

/// 用原始一基序号回查单张卡和当前播放资格，不因删除或归档重排结果。
async fn ordinal_detail(
    db: &DatabaseConnection,
    refs: &[AgentContentRef],
    position: u64,
) -> Result<ChatReply, StatusCode> {
    let Some(reference) = position
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .and_then(|index| refs.get(index))
    else {
        return Ok(search_message(&format!(
            "当前批有 {} 项，请提供有效序号。",
            refs.len()
        )));
    };
    let card = catalog::agent_search::rehydrate(db, &[*reference], true)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .into_iter()
        .next()
        .flatten();
    let Some(card) = card else {
        return Ok(search_message("影片已不可用。"));
    };
    let kind = match card.content {
        AgentContentRef::Movie(_) => "movie",
        AgentContentRef::Series(_) => "series",
    };
    let mut reply = content_label(&card.name, kind, card.is_private);
    append_metadata(&mut reply, card.year, &card.synopsis, &card.genres);
    if let Some(duration) = card.duration_seconds {
        reply.push_str(&format!("\n时长 {duration} 秒"));
    }
    Ok(local_reply(
        reply,
        "已查看搜索结果中的影片详情。".to_owned(),
    ))
}

/// 为澄清、分页终止或新批次提供不含片库明细的可存文字。
pub(super) fn search_message(message: &str) -> ChatReply {
    ChatReply {
        reply: message.to_owned(),
        ..Default::default()
    }
}
