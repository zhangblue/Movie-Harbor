pub use sea_orm_migration::prelude::*;

mod m20260911_000001_core_schema;
mod m20260911_000002_seed_genres;
mod m20260911_000003_public_catalog_indexes;
mod m20260912_000004_drop_episode_synopsis;
mod m20260912_000005_media_ownership;
mod m20261010_000006_private_content_and_viewers;

mod m20261026_000007_mcp_staged_poster;
mod m20261116_000008_agent_turn;
mod m20261116_000009_agent_local_reply;
mod m20261123_000010_viewer_playback_progress;
mod m20261204_000011_webvtt_subtitles;
mod m20261204_000012_season_display_names;

mod m20261230_000013_agent_search_snapshot;
mod m20261230_000014_screen_info;

/// 提供迁移器入口，供数据库升级和回滚时选择有序迁移。
pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    /// 在迁移器启动时返回按依赖排序的迁移，保证升级和回滚顺序一致。
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260911_000001_core_schema::Migration),
            Box::new(m20260911_000002_seed_genres::Migration),
            Box::new(m20260911_000003_public_catalog_indexes::Migration),
            Box::new(m20260912_000004_drop_episode_synopsis::Migration),
            Box::new(m20260912_000005_media_ownership::Migration),
            Box::new(m20261010_000006_private_content_and_viewers::Migration),
            Box::new(m20261026_000007_mcp_staged_poster::Migration),
            Box::new(m20261116_000008_agent_turn::Migration),
            Box::new(m20261116_000009_agent_local_reply::Migration),
            Box::new(m20261123_000010_viewer_playback_progress::Migration),
            Box::new(m20261204_000011_webvtt_subtitles::Migration),
            Box::new(m20261204_000012_season_display_names::Migration),
            Box::new(m20261230_000013_agent_search_snapshot::Migration),
            Box::new(m20261230_000014_screen_info::Migration),
        ]
    }
}
