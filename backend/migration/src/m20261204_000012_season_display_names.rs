use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
/// 为季添加可选显示名称，旧季仍可按序号正常展示。
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    /// 执行升级时为现有季增加可空列，不回填默认文字。
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE season ADD COLUMN name text")
            .await?;
        Ok(())
    }

    /// 回滚时移除新列，恢复只保存季序号的数据结构。
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE season DROP COLUMN name")
            .await?;
        Ok(())
    }
}
