use super::{dto::*, service::ServiceError};
use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, IsolationLevel,
    Statement, TransactionTrait,
};
use uuid::Uuid;

const PAGE_SIZE: i64 = 20;

// 账号、片名、发布状态和墓碑条件同时约束计数与分页。使用子串匹配保留关键词中的字面符号。
const FILTERED: &str = r#"
FROM viewer_playback_progress p
LEFT JOIN movie m ON m.id = p.movie_id
LEFT JOIN episode e ON e.id = p.episode_id
LEFT JOIN season se ON se.id = e.season_id
LEFT JOIN series s ON s.id = se.series_id
WHERE p.viewer_user_id = $1 AND NOT p.completed
  AND ($2 = '' OR strpos(lower(COALESCE(m.name, s.name)), lower($2)) > 0)
  AND p.position_seconds > 0 AND p.duration_seconds > 0
  AND p.position_seconds <= p.duration_seconds
  AND ((m.status = 'published' AND m.video_asset_id IS NOT NULL)
    OR (e.status = 'published' AND e.video_asset_id IS NOT NULL AND s.status = 'published'))
  AND NOT EXISTS (
    SELECT 1 FROM viewer_playback_removal r
    WHERE r.viewer_user_id = p.viewer_user_id AND r.removed_at >= p.client_updated_at
      AND (r.movie_id = m.id OR r.episode_id = e.id OR r.series_id = s.id)
  )
"#;

/// 按电影名或所属剧名过滤，在同一只读快照中读取当前账号可续播的记录总数和目标页。
pub async fn list(
    db: &DatabaseConnection,
    viewer_id: Uuid,
    page: u64,
    query: &str,
) -> Result<HistoryPage, ServiceError> {
    let offset = page
        .checked_sub(1)
        .and_then(|value| i64::try_from(value).ok())
        .and_then(|value| value.checked_mul(PAGE_SIZE))
        .ok_or(ServiceError::Invalid)?;
    let query = query.trim();
    // 计数与列表共用事务快照，避免其他设备写入造成同一响应内部不一致。
    let tx = db
        .begin_with_config(
            Some(IsolationLevel::RepeatableRead),
            Some(AccessMode::ReadOnly),
        )
        .await?;
    let count = tx
        .query_one(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!("SELECT COUNT(*) AS total {FILTERED}"),
            [viewer_id.into(), query.into()],
        ))
        .await?
        .ok_or(ServiceError::Database)?;
    let total: i64 = count.try_get("", "total")?;
    let items = if offset >= total {
        Vec::new()
    } else {
        HistoryItem::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "SELECT CASE WHEN m.id IS NOT NULL THEN 'movie' ELSE 'episode' END AS kind,
                        COALESCE(m.id, e.id) AS id, COALESCE(m.name, e.name) AS name,
                        s.id AS series_id, s.name AS series_name, se.number AS season_number, se.name AS season_name,
                        e.number AS episode_number, m.year,
                        COALESCE(m.is_private, s.is_private) AS is_private,
                        (SELECT a.storage_key FROM media_asset a
                         WHERE a.id = COALESCE(m.poster_asset_id, s.poster_asset_id)
                           AND a.purpose = 'poster') AS poster_storage_key,
                        p.position_seconds, p.duration_seconds,
                        p.client_updated_at AS updated_at
                 {FILTERED} ORDER BY p.client_updated_at DESC, p.id ASC LIMIT $3 OFFSET $4"
            ),
            [
                viewer_id.into(),
                query.into(),
                PAGE_SIZE.into(),
                offset.into(),
            ],
        ))
        .all(&tx)
        .await?
    };
    tx.commit().await?;
    Ok(HistoryPage {
        page,
        size: PAGE_SIZE,
        total,
        items,
    })
}
