use chrono::{DateTime, FixedOffset};
use sea_orm::FromQueryResult;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// 区分电影和单集进度目标，供路由参数与批量请求共享。
pub enum PlaybackTargetKind {
    Movie,
    Episode,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// 区分电影、单集和整剧删除范围，供墓碑同步使用。
pub enum RemovalTargetKind {
    Movie,
    Episode,
    Series,
}

#[derive(Clone, Debug, Deserialize)]
/// 承载单条播放位置和客户端时间，供 PUT 与批量合并解析。
pub struct ProgressInput {
    pub position_seconds: f64,
    pub duration_seconds: f64,
    pub completed: bool,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Clone, Debug, Deserialize)]
/// 承载批量播放位置及目标，供合并接口逐项处理。
pub struct ProgressMergeInput {
    pub kind: PlaybackTargetKind,
    pub id: Uuid,
    pub position_seconds: f64,
    pub duration_seconds: f64,
    pub completed: bool,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Clone, Debug, Deserialize)]
/// 承载剧集最近单集及客户端时间，供跨设备游标合并。
pub struct CursorInput {
    pub series_id: Uuid,
    pub episode_id: Uuid,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Clone, Debug, Deserialize)]
/// 承载删除目标和原始操作时间，供离线墓碑重试。
pub struct RemovalInput {
    pub kind: RemovalTargetKind,
    pub id: Uuid,
    pub removed_at: DateTime<FixedOffset>,
}

#[derive(Clone, Debug, Deserialize)]
/// 承载单条删除的原始客户端时间，目标由 DELETE 路径提供。
pub struct RemovalRequest {
    pub removed_at: DateTime<FixedOffset>,
}

#[derive(Clone, Debug, Default, Deserialize)]
/// 承载一次批量合并的进度、游标和删除操作。
pub struct MergeRequest {
    #[serde(default)]
    pub progress: Vec<ProgressMergeInput>,
    #[serde(default)]
    pub cursors: Vec<CursorInput>,
    #[serde(default)]
    pub removals: Vec<RemovalInput>,
}

#[derive(Clone, Debug, Serialize)]
/// 返回一条当前有效的规范播放进度，供前端刷新本地缓存。
pub struct ProgressRecord {
    pub kind: PlaybackTargetKind,
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_id: Option<Uuid>,
    pub position_seconds: f64,
    pub duration_seconds: f64,
    pub completed: bool,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Clone, Debug, Serialize)]
/// 返回一条当前有效的剧集游标，供播放器跨设备定位单集。
pub struct CursorRecord {
    pub series_id: Uuid,
    pub episode_id: Uuid,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
/// 表示单项合并是接受、忽略还是拒绝，供前端清理待同步队列。
pub enum MergeStatus {
    Accepted,
    Ignored,
    Rejected,
}

#[derive(Clone, Debug, Serialize)]
/// 描述单项合并结果及可选拒绝原因，供部分成功批次使用。
pub struct MergeItemResult {
    pub operation: &'static str,
    pub id: Uuid,
    pub status: MergeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

#[derive(Clone, Debug, Default, Serialize)]
/// 返回当前用户的规范进度、游标和本次逐项结果。
pub struct ProgressSnapshot {
    pub progress: Vec<ProgressRecord>,
    pub cursors: Vec<CursorRecord>,
    pub results: Vec<MergeItemResult>,
}

#[derive(Debug, Deserialize)]
/// 解析历史页码和片名关键词，缺省时获取全部历史的最新一页。
pub struct HistoryQuery {
    pub page: Option<u64>,
    pub q: Option<String>,
}

#[derive(Debug, Serialize, FromQueryResult)]
/// 返回可续播视频及显示所需元数据，单集额外提供所属剧集与季集编号。
pub struct HistoryItem {
    pub kind: String,
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season_number: Option<i32>,
    /// 自定义季名称，只在确有设置时提供。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_number: Option<i32>,
    pub year: Option<i32>,
    /// 电影取自身私密状态，单集继承所属剧集的私密状态。
    pub is_private: bool,
    #[serde(rename = "poster_url", serialize_with = "serialize_history_poster")]
    pub poster_storage_key: Option<String>,
    pub position_seconds: f64,
    pub duration_seconds: f64,
    pub updated_at: DateTime<FixedOffset>,
}

/// 将历史查询得到的海报键序列化为受控媒体地址，无效或缺失的键返回空值。
fn serialize_history_poster<S: serde::Serializer>(
    storage_key: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    storage_key
        .as_deref()
        .and_then(|key| crate::media::path::controlled_media_url(key, "poster"))
        .serialize(serializer)
}

#[derive(Debug, Serialize)]
/// 返回过滤后的历史记录总数、分页信息和当前页数据。
pub struct HistoryPage {
    pub page: u64,
    pub size: i64,
    pub total: i64,
    pub items: Vec<HistoryItem>,
}
