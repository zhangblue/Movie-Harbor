use sea_orm_migration::prelude::*;

/// 注册电影和单集字幕槽的迁移，由数据库迁移器按版本执行。
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    /// 升级时为已有内容增加可空字幕槽，并将字幕加入同一个独占归属表。
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 先取得媒体写事务共用的咨询锁，再锁内容及资产表，避免槽位与归属触发器更新之间出现写入窗口。
        // 两个归属函数在槽位变更时重建该对象的全部归属，由全局资产主键拒绝跨内容、跨槽位复用。
        manager.get_connection().execute_unprepared(r#"
SELECT pg_advisory_xact_lock(1296584018, 'media_asset'::regclass::int);
LOCK TABLE movie, episode, media_asset, media_asset_ownership IN ACCESS EXCLUSIVE MODE;

ALTER TABLE media_asset DROP CONSTRAINT media_asset_purpose_check,
  ADD CONSTRAINT media_asset_purpose_check CHECK (purpose IN ('poster', 'video', 'subtitle'));
ALTER TABLE media_asset_ownership DROP CONSTRAINT media_asset_ownership_slot_check,
  ADD CONSTRAINT media_asset_ownership_slot_check CHECK (slot IN ('poster', 'video', 'subtitle'));
ALTER TABLE movie ADD COLUMN subtitle_asset_id uuid REFERENCES media_asset(id) ON DELETE RESTRICT;
ALTER TABLE episode ADD COLUMN subtitle_asset_id uuid REFERENCES media_asset(id) ON DELETE RESTRICT;

CREATE OR REPLACE FUNCTION sync_movie_media_ownership() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP <> 'INSERT' THEN
    DELETE FROM media_asset_ownership WHERE owner_kind = 'movie' AND owner_id = OLD.id;
  END IF;
  IF TG_OP <> 'DELETE' THEN
    IF NEW.poster_asset_id IS NOT NULL THEN
      INSERT INTO media_asset_ownership VALUES (NEW.poster_asset_id, 'movie', NEW.id, 'poster');
    END IF;
    IF NEW.video_asset_id IS NOT NULL THEN
      INSERT INTO media_asset_ownership VALUES (NEW.video_asset_id, 'movie', NEW.id, 'video');
    END IF;
    IF NEW.subtitle_asset_id IS NOT NULL THEN
      INSERT INTO media_asset_ownership VALUES (NEW.subtitle_asset_id, 'movie', NEW.id, 'subtitle');
    END IF;
  END IF;
  RETURN COALESCE(NEW, OLD);
END $$;

CREATE OR REPLACE FUNCTION sync_episode_media_ownership() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP <> 'INSERT' THEN
    DELETE FROM media_asset_ownership WHERE owner_kind = 'episode' AND owner_id = OLD.id;
  END IF;
  IF TG_OP <> 'DELETE' THEN
    IF NEW.video_asset_id IS NOT NULL THEN
      INSERT INTO media_asset_ownership VALUES (NEW.video_asset_id, 'episode', NEW.id, 'video');
    END IF;
    IF NEW.subtitle_asset_id IS NOT NULL THEN
      INSERT INTO media_asset_ownership VALUES (NEW.subtitle_asset_id, 'episode', NEW.id, 'subtitle');
    END IF;
  END IF;
  RETURN COALESCE(NEW, OLD);
END $$;

CREATE OR REPLACE TRIGGER movie_media_ownership_write
  AFTER INSERT OR UPDATE OF poster_asset_id, video_asset_id, subtitle_asset_id ON movie
  FOR EACH ROW EXECUTE FUNCTION sync_movie_media_ownership();
CREATE OR REPLACE TRIGGER episode_media_ownership_write
  AFTER INSERT OR UPDATE OF video_asset_id, subtitle_asset_id ON episode
  FOR EACH ROW EXECUTE FUNCTION sync_episode_media_ownership();
"#).await?;
        Ok(())
    }

    /// 回退前拒绝任何现存字幕资产或引用，再恢复旧槽位约束与触发器。
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 在同一组锁下完成预检与回退，确保检查通过后没有事务仍能登记字幕。
        // 既有海报和视频归属无需重建，旧版函数继续维护对应的独占槽位。
        manager
            .get_connection()
            .execute_unprepared(
                r#"
SELECT pg_advisory_xact_lock(1296584018, 'media_asset'::regclass::int);
LOCK TABLE movie, episode, media_asset, media_asset_ownership IN ACCESS EXCLUSIVE MODE;

DO $$ BEGIN
  IF EXISTS (SELECT 1 FROM media_asset WHERE purpose = 'subtitle')
    OR EXISTS (SELECT 1 FROM media_asset_ownership WHERE slot = 'subtitle')
    OR EXISTS (SELECT 1 FROM movie WHERE subtitle_asset_id IS NOT NULL)
    OR EXISTS (SELECT 1 FROM episode WHERE subtitle_asset_id IS NOT NULL)
  THEN
    RAISE EXCEPTION 'subtitle media assets and references must be removed before downgrade';
  END IF;
END $$;

CREATE OR REPLACE FUNCTION sync_movie_media_ownership() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP <> 'INSERT' THEN
    DELETE FROM media_asset_ownership WHERE owner_kind = 'movie' AND owner_id = OLD.id;
  END IF;
  IF TG_OP <> 'DELETE' THEN
    IF NEW.poster_asset_id IS NOT NULL THEN
      INSERT INTO media_asset_ownership VALUES (NEW.poster_asset_id, 'movie', NEW.id, 'poster');
    END IF;
    IF NEW.video_asset_id IS NOT NULL THEN
      INSERT INTO media_asset_ownership VALUES (NEW.video_asset_id, 'movie', NEW.id, 'video');
    END IF;
  END IF;
  RETURN COALESCE(NEW, OLD);
END $$;

CREATE OR REPLACE FUNCTION sync_episode_media_ownership() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP <> 'INSERT' THEN
    DELETE FROM media_asset_ownership WHERE owner_kind = 'episode' AND owner_id = OLD.id;
  END IF;
  IF TG_OP <> 'DELETE' AND NEW.video_asset_id IS NOT NULL THEN
    INSERT INTO media_asset_ownership VALUES (NEW.video_asset_id, 'episode', NEW.id, 'video');
  END IF;
  RETURN COALESCE(NEW, OLD);
END $$;

CREATE OR REPLACE TRIGGER movie_media_ownership_write
  AFTER INSERT OR UPDATE OF poster_asset_id, video_asset_id ON movie
  FOR EACH ROW EXECUTE FUNCTION sync_movie_media_ownership();
CREATE OR REPLACE TRIGGER episode_media_ownership_write
  AFTER INSERT OR UPDATE OF video_asset_id ON episode
  FOR EACH ROW EXECUTE FUNCTION sync_episode_media_ownership();

ALTER TABLE episode DROP COLUMN subtitle_asset_id;
ALTER TABLE movie DROP COLUMN subtitle_asset_id;
ALTER TABLE media_asset_ownership DROP CONSTRAINT media_asset_ownership_slot_check,
  ADD CONSTRAINT media_asset_ownership_slot_check CHECK (slot IN ('poster', 'video'));
ALTER TABLE media_asset DROP CONSTRAINT media_asset_purpose_check,
  ADD CONSTRAINT media_asset_purpose_check CHECK (purpose IN ('poster', 'video'));
"#,
            )
            .await?;
        Ok(())
    }
}
