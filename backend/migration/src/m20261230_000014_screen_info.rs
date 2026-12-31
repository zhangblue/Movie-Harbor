use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
/// 为电影和整剧增加可选的评分、演职人员及来源资料。
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    /// 升级时为已有内容保留空值，避免填入未经核实的评分或名单。
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE movie ADD COLUMN screen_info jsonb;
             ALTER TABLE series ADD COLUMN screen_info jsonb;",
            )
            .await?;
        Ok(())
    }

    /// 回滚时移除两类内容新增的展示资料列。
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE movie DROP COLUMN screen_info;
             ALTER TABLE series DROP COLUMN screen_info;",
            )
            .await?;
        Ok(())
    }
}
