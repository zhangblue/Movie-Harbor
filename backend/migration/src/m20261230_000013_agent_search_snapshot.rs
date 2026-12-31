use sea_orm_migration::prelude::*;

/// 为成功的助手搜索轮次保存可恢复的版本化快照，旧轮次保持空值。
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    /// 升级时增加可空列，旧对话及其账号约束无需回填。
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE agent_turn ADD COLUMN search_snapshot jsonb")
            .await?;
        Ok(())
    }

    /// 回滚前锁定对话表，存在快照时要求先保留数据再显式清空。
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                r#"
LOCK TABLE agent_turn IN ACCESS EXCLUSIVE MODE;
DO $$ BEGIN
  IF EXISTS (SELECT 1 FROM agent_turn WHERE search_snapshot IS NOT NULL) THEN
    RAISE EXCEPTION 'agent search snapshots must be backed up and cleared before rollback';
  END IF;
END $$;
ALTER TABLE agent_turn DROP COLUMN search_snapshot;
"#,
            )
            .await?;
        Ok(())
    }
}
