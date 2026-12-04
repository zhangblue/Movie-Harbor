use sea_orm::{
    ConnectionTrait, Database, DatabaseTransaction, DbBackend, Statement, TransactionTrait,
};
use sea_orm_migration::MigratorTrait;
use uuid::Uuid;

mod support;

// 列出最新迁移后的数据表，供全部建表和回滚检查复用。
const TABLES: [&str; 18] = [
    "admin_user",
    "admin_session",
    "genre",
    "media_asset",
    "movie",
    "series",
    "season",
    "episode",
    "movie_genre",
    "series_genre",
    "media_asset_ownership",
    "viewer_user",
    "viewer_session",
    "mcp_staged_poster",
    "agent_turn",
    "viewer_playback_progress",
    "viewer_series_cursor",
    "viewer_playback_removal",
];

/// 验证旧内容升级后默认公开，以及私密字段和用户表可回滚。
#[tokio::test]
async fn private_content_upgrade_preserves_public_defaults_and_is_reversible() {
    // 停在私密内容迁移前并写入旧数据，才能检验升级默认值。
    let db = support::TestDatabase::at_migration("private_upgrade", Some(5)).await;
    db.execute_unprepared("INSERT INTO movie (id, name) VALUES ('10000000-0000-0000-0000-000000000001', 'Existing'); INSERT INTO series (id, name) VALUES ('20000000-0000-0000-0000-000000000001', 'Existing')").await.unwrap();
    migration::Migrator::up(&*db, Some(1)).await.unwrap();
    for table in ["movie", "series"] {
        let row = db
            .query_one(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT is_private FROM {table} WHERE name = 'Existing'"),
            ))
            .await
            .unwrap()
            .unwrap();
        assert!(!row.try_get::<bool>("", "is_private").unwrap());
    }
    let row = db.query_one(Statement::from_string(DbBackend::Postgres,
        "SELECT count(*) AS count FROM information_schema.columns WHERE table_schema=current_schema() AND table_name IN ('season', 'episode') AND column_name='is_private'")).await.unwrap().unwrap();
    assert_eq!(row.try_get::<i64>("", "count").unwrap(), 0);
    for index in [
        "viewer_session_user_idx",
        "viewer_session_expiry_idx",
        "movie_public_catalog_idx",
        "series_public_catalog_idx",
    ] {
        let row = db
            .query_one(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT to_regclass($1)::text AS relation",
                [index.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        assert!(
            row.try_get::<Option<String>>("", "relation")
                .unwrap()
                .is_some()
        );
    }
    migration::Migrator::down(&*db, Some(1)).await.unwrap();
    let row = db.query_one(Statement::from_string(DbBackend::Postgres,
        "SELECT count(*) AS count FROM information_schema.columns WHERE table_schema=current_schema() AND table_name IN ('movie', 'series') AND column_name='is_private'")).await.unwrap().unwrap();
    assert_eq!(row.try_get::<i64>("", "count").unwrap(), 0);
    for table in ["viewer_user", "viewer_session"] {
        let row = db
            .query_one(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT to_regclass($1)::text AS relation",
                [table.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<Option<String>>("", "relation").unwrap(), None);
    }
    migration::Migrator::up(&*db, None).await.unwrap();
}

/// 验证普通用户名、会话约束和删除用户时的级联行为。
#[tokio::test]
async fn private_viewer_schema_enforces_uniqueness_checks_and_session_cascade() {
    use movie_harbor_api::entities::{viewer_session, viewer_user};
    use sea_orm::{EntityTrait, ModelTrait};

    let db = isolated_database().await;
    migration::Migrator::up(&db, None).await.unwrap();
    sql(&db, "INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES ('30000000-0000-0000-0000-000000000001', 'Summer', 'summer', 'password-hash')").await;
    for username in ["summer", " Summer "] {
        rejects(&db, &format!("INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES (gen_random_uuid(), '{username}', 'summer', 'password-hash')"), "23505").await;
    }
    for (username, normalized) in [("   ", "blank"), ("Valid", "")] {
        rejects(&db, &format!("INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES (gen_random_uuid(), '{username}', '{normalized}', 'password-hash')"), "23514").await;
    }
    rejects(&db, "UPDATE viewer_user SET version=0", "23514").await;
    sql(&db, "INSERT INTO viewer_session (id, viewer_user_id, token_hash, csrf_token_hash, expires_at) VALUES ('40000000-0000-0000-0000-000000000001', '30000000-0000-0000-0000-000000000001', 'token-hash', 'csrf-hash', CURRENT_TIMESTAMP + INTERVAL '1 hour')").await;
    let user = viewer_user::Entity::find().one(&db).await.unwrap().unwrap();
    assert_eq!(user.username, "Summer");
    assert_eq!(user.normalized_username, "summer");
    assert_eq!(user.version, 1);
    assert!(user.last_login_at.is_none());
    let session = user
        .find_related(viewer_session::Entity)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.token_hash, "token-hash");
    assert_eq!(session.csrf_token_hash, "csrf-hash");
    assert!(session.expires_at > session.created_at);
    assert_eq!(
        session
            .find_related(viewer_user::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .id,
        user.id
    );
    rejects(&db, "INSERT INTO viewer_session (id, viewer_user_id, token_hash, csrf_token_hash, expires_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000001', 'token-hash', 'other-csrf-hash', CURRENT_TIMESTAMP)", "23505").await;
    rejects(&db, "INSERT INTO viewer_session (id, viewer_user_id, token_hash, csrf_token_hash, expires_at) VALUES (gen_random_uuid(), gen_random_uuid(), 'other-token', 'csrf-hash', CURRENT_TIMESTAMP)", "23503").await;
    for table in ["movie", "series"] {
        rejects(&db, &format!("INSERT INTO {table} (id, name, is_private) VALUES (gen_random_uuid(), 'Invalid', NULL)"), "23502").await;
    }
    sql(&db, "DELETE FROM viewer_user").await;
    let row = db
        .query_one(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS count FROM viewer_session",
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get::<i64>("", "count").unwrap(), 0);
    sql(&db, "INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES (gen_random_uuid(), 'summer', 'summer', 'new-password-hash')").await;
    db.rollback().await.unwrap();
}

/// 验证观看进度、剧集游标和删除墓碑的目标约束、级联关系及可逆迁移。
#[tokio::test]
async fn viewer_progress_schema_is_reversible_and_enforces_targets() {
    let db = isolated_database().await;
    // 固定在观看进度迁移版本，确保回退验证始终针对该迁移。
    migration::Migrator::up(&db, Some(10)).await.unwrap();
    sql(&db, "INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES ('30000000-0000-0000-0000-000000000010', 'Viewer', 'viewer', 'hash'); INSERT INTO movie (id, name) VALUES ('10000000-0000-0000-0000-000000000010', 'Movie'); INSERT INTO series (id, name) VALUES ('20000000-0000-0000-0000-000000000010', 'Series'); INSERT INTO season (id, series_id, number) VALUES ('21000000-0000-0000-0000-000000000010', '20000000-0000-0000-0000-000000000010', 1); INSERT INTO episode (id, season_id, number, name) VALUES ('22000000-0000-0000-0000-000000000010', '21000000-0000-0000-0000-000000000010', 1, 'Episode')").await;
    sql(&db, "INSERT INTO viewer_playback_progress (id, viewer_user_id, movie_id, position_seconds, duration_seconds, client_updated_at) VALUES ('40000000-0000-0000-0000-000000000010', '30000000-0000-0000-0000-000000000010', '10000000-0000-0000-0000-000000000010', 15, 120, CURRENT_TIMESTAMP); INSERT INTO viewer_playback_progress (id, viewer_user_id, episode_id, position_seconds, duration_seconds, completed, client_updated_at) VALUES ('40000000-0000-0000-0000-000000000011', '30000000-0000-0000-0000-000000000010', '22000000-0000-0000-0000-000000000010', 120, 120, true, CURRENT_TIMESTAMP); INSERT INTO viewer_series_cursor (viewer_user_id, series_id, episode_id, client_updated_at) VALUES ('30000000-0000-0000-0000-000000000010', '20000000-0000-0000-0000-000000000010', '22000000-0000-0000-0000-000000000010', CURRENT_TIMESTAMP); INSERT INTO viewer_playback_removal (id, viewer_user_id, series_id, removed_at) VALUES ('50000000-0000-0000-0000-000000000010', '30000000-0000-0000-0000-000000000010', '20000000-0000-0000-0000-000000000010', CURRENT_TIMESTAMP)").await;

    for statement in [
        "INSERT INTO viewer_playback_progress (id, viewer_user_id, position_seconds, duration_seconds, client_updated_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', 1, 2, CURRENT_TIMESTAMP)",
        "INSERT INTO viewer_playback_progress (id, viewer_user_id, movie_id, episode_id, position_seconds, duration_seconds, client_updated_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', '10000000-0000-0000-0000-000000000010', '22000000-0000-0000-0000-000000000010', 1, 2, CURRENT_TIMESTAMP)",
        "INSERT INTO viewer_playback_progress (id, viewer_user_id, movie_id, position_seconds, duration_seconds, client_updated_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', '10000000-0000-0000-0000-000000000010', -1, 2, CURRENT_TIMESTAMP)",
        "INSERT INTO viewer_playback_progress (id, viewer_user_id, movie_id, position_seconds, duration_seconds, client_updated_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', '10000000-0000-0000-0000-000000000010', 3, 2, CURRENT_TIMESTAMP)",
        "INSERT INTO viewer_playback_progress (id, viewer_user_id, movie_id, position_seconds, duration_seconds, client_updated_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', '10000000-0000-0000-0000-000000000010', 1, 'Infinity'::float8, CURRENT_TIMESTAMP)",
        "INSERT INTO viewer_playback_progress (id, viewer_user_id, movie_id, position_seconds, duration_seconds, client_updated_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', '10000000-0000-0000-0000-000000000010', 1, 'NaN'::float8, CURRENT_TIMESTAMP)",
        "INSERT INTO viewer_playback_removal (id, viewer_user_id, movie_id, series_id, removed_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', '10000000-0000-0000-0000-000000000010', '20000000-0000-0000-0000-000000000010', CURRENT_TIMESTAMP)",
    ] {
        rejects(&db, statement, "23514").await;
    }
    rejects(&db, "INSERT INTO viewer_playback_progress (id, viewer_user_id, movie_id, position_seconds, duration_seconds, client_updated_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', '10000000-0000-0000-0000-000000000010', 30, 120, CURRENT_TIMESTAMP)", "23505").await;
    rejects(&db, "INSERT INTO viewer_playback_removal (id, viewer_user_id, series_id, removed_at) VALUES (gen_random_uuid(), '30000000-0000-0000-0000-000000000010', '20000000-0000-0000-0000-000000000010', CURRENT_TIMESTAMP)", "23505").await;

    sql(&db, "DELETE FROM episode WHERE id='22000000-0000-0000-0000-000000000010'; DELETE FROM movie WHERE id='10000000-0000-0000-0000-000000000010'").await;
    let row = db.query_one(Statement::from_string(DbBackend::Postgres, "SELECT (SELECT count(*) FROM viewer_playback_progress) + (SELECT count(*) FROM viewer_series_cursor) AS count")).await.unwrap().unwrap();
    assert_eq!(row.try_get::<i64>("", "count").unwrap(), 0);
    sql(
        &db,
        "DELETE FROM viewer_user WHERE id='30000000-0000-0000-0000-000000000010'",
    )
    .await;
    let row = db
        .query_one(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS count FROM viewer_playback_removal",
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get::<i64>("", "count").unwrap(), 0);

    migration::Migrator::down(&db, Some(1)).await.unwrap();
    for table in [
        "viewer_playback_progress",
        "viewer_series_cursor",
        "viewer_playback_removal",
    ] {
        let row = db
            .query_one(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT to_regclass($1)::text AS relation",
                [table.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<Option<String>>("", "relation").unwrap(), None);
    }
    sql(&db, "SELECT * FROM viewer_user LIMIT 0; SELECT * FROM movie LIMIT 0; SELECT * FROM series LIMIT 0; SELECT * FROM episode LIMIT 0").await;
    db.rollback().await.unwrap();
}

/// 在迁移测试准备时创建事务内的独立 schema，回滚即可丢弃测试结构。
async fn isolated_database() -> DatabaseTransaction {
    let url = std::env::var("TEST_DATABASE_URL").expect(
        "TEST_DATABASE_URL is required; start PostgreSQL with docker compose -f docker-compose.test.yml up -d postgres",
    );
    let db = Database::connect(url).await.unwrap();
    let tx = db.begin().await.unwrap();
    let schema = format!("migration_test_{}", Uuid::new_v4().simple());
    // 将 search_path 限定到独立 schema，避免并行测试互相覆盖表结构。
    tx.execute_unprepared(&format!(
        "CREATE SCHEMA {schema}; SET LOCAL search_path TO {schema}"
    ))
    .await
    .unwrap();
    tx
}

/// 在迁移测试准备和验证阶段执行预期成功的 SQL。
async fn sql(db: &DatabaseTransaction, statement: &str) {
    db.execute_unprepared(statement).await.unwrap();
}

/// 对预期违反约束的 SQL 检查 PostgreSQL 错误码，并保留外层事务。
async fn rejects(db: &DatabaseTransaction, statement: &str, code: &str) {
    // 使用保存点隔离预期错误，否则事务会进入失败状态而阻断后续断言。
    let savepoint = db.begin().await.unwrap();
    let error = savepoint.execute_unprepared(statement).await.unwrap_err();
    let sea_orm::DbErr::Exec(sea_orm::RuntimeErr::SqlxError(error)) = error else {
        panic!("expected PostgreSQL constraint violation: {error}");
    };
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some(code)
    );
    savepoint.rollback().await.unwrap();
}

/// 验证核心表经过完整升级、回滚和再次升级后仍按预期存在。
#[tokio::test]
async fn core_schema_is_reversible() {
    let db = isolated_database().await;
    migration::Migrator::up(&db, None).await.unwrap();
    for table in TABLES {
        sql(&db, &format!("SELECT * FROM {table} LIMIT 0")).await;
    }
    migration::Migrator::down(&db, None).await.unwrap();
    for table in TABLES {
        let row = db
            .query_one(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT to_regclass($1)::text AS relation",
                [table.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<Option<String>>("", "relation").unwrap(), None);
    }
    migration::Migrator::up(&db, None).await.unwrap();
    for table in TABLES {
        sql(&db, &format!("SELECT * FROM {table} LIMIT 0")).await;
    }
    db.rollback().await.unwrap();
}

/// 验证带旧简介数据的单集可升级，并可回滚重建简介列。
#[tokio::test]
async fn episode_synopsis_migration_is_reversible() {
    let db = isolated_database().await;
    migration::Migrator::up(&db, Some(3)).await.unwrap();
    sql(
        &db,
        "INSERT INTO series (id, name) VALUES ('00000000-0000-0000-0000-000000000001', 'Series')",
    )
    .await;
    sql(&db, "INSERT INTO season (id, series_id, number) VALUES ('00000000-0000-0000-0000-000000000011', '00000000-0000-0000-0000-000000000001', 1)").await;
    sql(&db, "INSERT INTO episode (id, season_id, number, name, synopsis) VALUES ('00000000-0000-0000-0000-000000000021', '00000000-0000-0000-0000-000000000011', 1, 'Pilot', 'remove me')").await;
    migration::Migrator::up(&db, Some(1)).await.unwrap();
    let row = db.query_one(Statement::from_string(DbBackend::Postgres,
        "SELECT count(*)::bigint AS count FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='episode' AND column_name='synopsis'")).await.unwrap().unwrap();
    assert_eq!(row.try_get::<i64>("", "count").unwrap(), 0);
    migration::Migrator::down(&db, Some(1)).await.unwrap();
    sql(&db, "INSERT INTO episode (id, season_id, number, name) VALUES (gen_random_uuid(), '00000000-0000-0000-0000-000000000011', 2, 'Second')").await;
    db.rollback().await.unwrap();
}

/// 验证旧版存在待处理清理任务时媒体所有权迁移会拒绝升级。
#[tokio::test]
async fn media_ownership_migration_rejects_pending_cleanup_jobs() {
    let db = isolated_database().await;
    migration::Migrator::up(&db, Some(4)).await.unwrap();
    sql(&db, "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('10000000-0000-0000-0000-000000000001', 'video/10/10000000000000000000000000000001.mp4', 'video.mp4', 'video/mp4', 32, 'video')").await;
    sql(&db, "INSERT INTO file_cleanup_job (id, media_asset_id) VALUES (gen_random_uuid(), '10000000-0000-0000-0000-000000000001')").await;

    let error = migration::Migrator::up(&db, None).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("pending media cleanup jobs must be resolved"),
        "unexpected migration error: {error}"
    );
    db.rollback().await.unwrap();
}

/// 验证旧版存在共享媒体时媒体所有权迁移会拒绝升级。
#[tokio::test]
async fn media_ownership_migration_rejects_shared_assets() {
    let db = isolated_database().await;
    migration::Migrator::up(&db, Some(4)).await.unwrap();
    sql(&db, "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('10000000-0000-0000-0000-000000000002', 'poster/10/10000000000000000000000000000002.png', 'poster.png', 'image/png', 32, 'poster')").await;
    sql(&db, "INSERT INTO movie (id, name, poster_asset_id, video_asset_id) VALUES ('20000000-0000-0000-0000-000000000001', 'Movie', '10000000-0000-0000-0000-000000000002', '10000000-0000-0000-0000-000000000002')").await;

    let error = migration::Migrator::up(&db, None).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("shared media assets must be resolved"),
        "unexpected migration error: {error}"
    );
    db.rollback().await.unwrap();
}

/// 验证升级后的跨槽位独占约束及回滚后旧清理表的恢复。
#[tokio::test]
async fn media_ownership_migration_enforces_exclusive_assets_and_is_reversible() {
    let db = isolated_database().await;
    migration::Migrator::up(&db, Some(4)).await.unwrap();
    sql(&db, "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('10000000-0000-0000-0000-000000000003', 'poster/10/10000000000000000000000000000003.png', 'poster.png', 'image/png', 32, 'poster')").await;
    migration::Migrator::up(&db, Some(1)).await.unwrap();
    let cleanup = db
        .query_one(Statement::from_string(
            DbBackend::Postgres,
            "SELECT to_regclass('file_cleanup_job')::text AS relation",
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        cleanup.try_get::<Option<String>>("", "relation").unwrap(),
        None
    );

    sql(&db, "INSERT INTO movie (id, name, poster_asset_id) VALUES ('20000000-0000-0000-0000-000000000002', 'Movie', '10000000-0000-0000-0000-000000000003')").await;
    rejects(&db, "UPDATE movie SET video_asset_id = poster_asset_id WHERE id = '20000000-0000-0000-0000-000000000002'", "23505").await;
    sql(
        &db,
        "INSERT INTO series (id, name) VALUES ('30000000-0000-0000-0000-000000000001', 'Series')",
    )
    .await;
    rejects(&db, "UPDATE series SET poster_asset_id = '10000000-0000-0000-0000-000000000003' WHERE id = '30000000-0000-0000-0000-000000000001'", "23505").await;
    sql(&db, "INSERT INTO season (id, series_id, number) VALUES ('40000000-0000-0000-0000-000000000001', '30000000-0000-0000-0000-000000000001', 1); INSERT INTO episode (id, season_id, number, name) VALUES ('50000000-0000-0000-0000-000000000001', '40000000-0000-0000-0000-000000000001', 1, 'Episode')").await;
    rejects(&db, "UPDATE episode SET video_asset_id = '10000000-0000-0000-0000-000000000003' WHERE id = '50000000-0000-0000-0000-000000000001'", "23505").await;
    sql(&db, "DELETE FROM movie WHERE id = '20000000-0000-0000-0000-000000000002'; UPDATE series SET poster_asset_id = '10000000-0000-0000-0000-000000000003' WHERE id = '30000000-0000-0000-0000-000000000001'").await;

    migration::Migrator::down(&db, Some(1)).await.unwrap();
    sql(&db, "SELECT * FROM file_cleanup_job LIMIT 0").await;
    sql(&db, "UPDATE episode SET video_asset_id = '10000000-0000-0000-0000-000000000003' WHERE id = '50000000-0000-0000-0000-000000000001'").await;
    db.rollback().await.unwrap();
}

/// 验证电影和剧集并发争用同一媒体时只有一个所有者能提交。
#[tokio::test]
async fn media_ownership_constraint_serializes_concurrent_cross_table_claims() {
    let database = support::TestDatabase::migrated("ownership_concurrent").await;
    let db = database.connection();
    db.execute_unprepared("INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('10000000-0000-0000-0000-000000000004', 'poster/10/10000000000000000000000000000004.png', 'poster.png', 'image/png', 32, 'poster'); INSERT INTO series (id, name) VALUES ('30000000-0000-0000-0000-000000000004', 'Concurrent series')").await.unwrap();
    // 先在未提交事务中占用媒体，使另一连接触发真实的唯一约束竞争。
    let first = db.begin().await.unwrap();
    first.execute_unprepared("INSERT INTO movie (id, name, poster_asset_id) VALUES ('20000000-0000-0000-0000-000000000004', 'Concurrent movie', '10000000-0000-0000-0000-000000000004')").await.unwrap();

    let competing_db = db.clone();
    // 在另一连接中争用已被未提交电影占据的媒体，首个事务提交后此写入应遭唯一约束拒绝。
    let competing = tokio::spawn(async move {
        competing_db.execute_unprepared("UPDATE series SET poster_asset_id='10000000-0000-0000-0000-000000000004' WHERE id='30000000-0000-0000-0000-000000000004'").await
    });
    tokio::task::yield_now().await;
    // 提交首个所有者以释放等待者，再检查竞争写入被唯一约束拒绝。
    first.commit().await.unwrap();
    let error = tokio::time::timeout(std::time::Duration::from_secs(5), competing)
        .await
        .expect("competing ownership claim remained blocked")
        .unwrap()
        .unwrap_err();
    let sea_orm::DbErr::Exec(sea_orm::RuntimeErr::SqlxError(error)) = error else {
        panic!("expected PostgreSQL unique violation");
    };
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23505")
    );
}

/// 验证旧版写入无法穿过迁移预检与安装约束之间的窗口。
#[tokio::test]
async fn media_ownership_migration_blocks_v4_writes_across_preflight_and_installation() {
    const MIGRATION_BARRIER: i64 = 0x4d48_4d45_4449_4135;
    let database = support::TestDatabase::at_migration("ownership_upgrade_lock", Some(4)).await;
    let db = database.connection();
    db.execute_unprepared("INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('10000000-0000-0000-0000-000000000005', 'poster/10/10000000000000000000000000000005.png', 'poster.png', 'image/png', 32, 'poster'); INSERT INTO movie (id, name, poster_asset_id) VALUES ('20000000-0000-0000-0000-000000000005', 'Existing owner', '10000000-0000-0000-0000-000000000005'); INSERT INTO series (id, name) VALUES ('30000000-0000-0000-0000-000000000005', 'Competing owner')").await.unwrap();
    // 持有迁移的咨询锁，让迁移在取得旧表锁后停住，构造可控竞争窗口。
    let blocker = db.begin().await.unwrap();
    blocker
        .execute_unprepared(&format!(
            "SELECT pg_advisory_xact_lock({MIGRATION_BARRIER})"
        ))
        .await
        .unwrap();

    let migration_db = db.clone();
    // 独立运行升级以观察其先取得旧表锁、再等待咨询锁的阶段，随后才发起旧版写入。
    let mut migration =
        tokio::spawn(async move { migration::Migrator::up(&migration_db, None).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let row = db.query_one(Statement::from_string(DbBackend::Postgres,
                "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation=to_regclass('movie') AND mode='AccessExclusiveLock' AND granted) AS locked")).await.unwrap().unwrap();
            if row.try_get::<bool>("", "locked").unwrap() {
                break;
            }
            assert!(!migration.is_finished(), "migration crossed the test barrier before locking v4 tables");
            tokio::task::yield_now().await;
        }
    }).await.expect("migration never acquired its v4 table locks");

    // 在迁移持锁期间发起两种旧版写入，超时断言确认它们尚未穿过锁。
    let cleanup_db = db.clone();
    let mut cleanup_write = tokio::spawn(async move {
        cleanup_db.execute_unprepared("INSERT INTO file_cleanup_job (id, media_asset_id) VALUES (gen_random_uuid(), '10000000-0000-0000-0000-000000000005')").await
    });
    let shared_db = db.clone();
    // 并发提交旧版共享媒体更新，与清理写入共同验证迁移预检及安装期间都受表锁保护。
    let mut shared_write = tokio::spawn(async move {
        shared_db.execute_unprepared("UPDATE series SET poster_asset_id='10000000-0000-0000-0000-000000000005' WHERE id='30000000-0000-0000-0000-000000000005'").await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), &mut cleanup_write)
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), &mut shared_write)
            .await
            .is_err()
    );

    // 释放屏障后等待迁移安装约束，再确认旧写入均失败。
    blocker.rollback().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), &mut migration)
        .await
        .expect("migration remained blocked")
        .unwrap()
        .unwrap();
    assert!(cleanup_write.await.unwrap().is_err());
    assert!(shared_write.await.unwrap().is_err());
}

/// 验证完整迁移后目录层级和字段约束拒绝无效记录。
#[tokio::test]
async fn core_schema_enforces_catalog_constraints() {
    let db = isolated_database().await;
    migration::Migrator::up(&db, None).await.unwrap();
    sql(&db, "INSERT INTO series (id, name) VALUES ('00000000-0000-0000-0000-000000000001', 'Series'), ('00000000-0000-0000-0000-000000000002', 'Other series')").await;
    sql(&db, "INSERT INTO season (id, series_id, number) VALUES ('00000000-0000-0000-0000-000000000011', '00000000-0000-0000-0000-000000000001', 1), ('00000000-0000-0000-0000-000000000012', '00000000-0000-0000-0000-000000000002', 1)").await;
    rejects(&db, "INSERT INTO season (id, series_id, number) VALUES (gen_random_uuid(), '00000000-0000-0000-0000-000000000001', 1)", "23505").await;
    sql(&db, "INSERT INTO episode (id, season_id, number, name) VALUES (gen_random_uuid(), '00000000-0000-0000-0000-000000000011', 1, 'Pilot'), (gen_random_uuid(), '00000000-0000-0000-0000-000000000012', 1, 'Another pilot')").await;
    rejects(&db, "INSERT INTO episode (id, season_id, number, name) VALUES (gen_random_uuid(), '00000000-0000-0000-0000-000000000011', 1, 'Duplicate')", "23505").await;
    sql(
        &db,
        "INSERT INTO genre (id, name) VALUES (gen_random_uuid(), 'Drama')",
    )
    .await;
    rejects(
        &db,
        "INSERT INTO genre (id, name) VALUES (gen_random_uuid(), 'Drama')",
        "23505",
    )
    .await;
    for name in ["''", "'   '", "NULL"] {
        rejects(
            &db,
            &format!("INSERT INTO movie (id, name) VALUES (gen_random_uuid(), {name})"),
            if name == "NULL" { "23502" } else { "23514" },
        )
        .await;
    }
    for status in ["draft", "published", "archived"] {
        sql(&db, &format!("INSERT INTO movie (id, name, status) VALUES (gen_random_uuid(), 'Movie', '{status}')")).await;
        sql(&db, &format!("INSERT INTO series (id, name, status) VALUES (gen_random_uuid(), 'Series', '{status}')")).await;
        sql(&db, &format!("INSERT INTO episode (id, season_id, number, name, status) VALUES (gen_random_uuid(), '00000000-0000-0000-0000-000000000011', {}, 'Episode', '{status}')", match status { "draft" => 2, "published" => 3, _ => 4 })).await;
    }
    for table in ["movie", "series", "episode"] {
        rejects(
            &db,
            &format!("UPDATE {table} SET status = 'deleted'"),
            "23514",
        )
        .await;
        rejects(&db, &format!("UPDATE {table} SET version = 0"), "23514").await;
    }
    rejects(&db, "UPDATE episode SET name = ''", "23514").await;
    rejects(&db, "UPDATE season SET number = 0", "23514").await;
    rejects(&db, "UPDATE episode SET number = 0", "23514").await;
    db.rollback().await.unwrap();
}

/// 验证媒体仍被内容引用时外键阻止破坏引用完整性的操作。
#[tokio::test]
async fn foreign_keys_protect_media_references() {
    let db = isolated_database().await;
    migration::Migrator::up(&db, None).await.unwrap();
    sql(&db, "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('00000000-0000-0000-0000-000000000021', 'video/21.mp4', 'video.mp4', 'video/mp4', 32, 'video')").await;
    sql(
        &db,
        "INSERT INTO series (id, name) VALUES ('00000000-0000-0000-0000-000000000001', 'Series')",
    )
    .await;
    sql(&db, "INSERT INTO season (id, series_id, number) VALUES ('00000000-0000-0000-0000-000000000011', '00000000-0000-0000-0000-000000000001', 1)").await;
    sql(&db, "INSERT INTO episode (id, season_id, number, name, video_asset_id) VALUES (gen_random_uuid(), '00000000-0000-0000-0000-000000000011', 1, 'Pilot', '00000000-0000-0000-0000-000000000021')").await;
    sql(
        &db,
        "INSERT INTO genre (id, name) VALUES ('00000000-0000-0000-0000-000000000031', 'Drama')",
    )
    .await;
    sql(&db, "INSERT INTO series_genre (series_id, genre_id) VALUES ('00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000031')").await;
    rejects(
        &db,
        "INSERT INTO series_genre SELECT * FROM series_genre",
        "23505",
    )
    .await;
    rejects(&db, "DELETE FROM genre", "23503").await;
    rejects(&db, "DELETE FROM media_asset", "23503").await;
    rejects(&db, "INSERT INTO movie (id, name, video_asset_id) VALUES (gen_random_uuid(), 'Movie', gen_random_uuid())", "23503").await;
    sql(&db, "DELETE FROM series").await;
    for table in ["season", "episode", "series_genre"] {
        let row = db
            .query_one(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT count(*) AS count FROM {table}"),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<i64>("", "count").unwrap(), 0);
    }
    sql(&db, "DELETE FROM media_asset; DELETE FROM genre").await;
    db.rollback().await.unwrap();
}

/// 验证迁移后的实体关联可读取目录层级、题材、媒体和会话。
#[tokio::test]
async fn entities_load_catalog_hierarchy_genres_media_and_sessions() {
    use movie_harbor_api::entities::{
        admin_session, admin_user, episode, genre, media_asset, movie, movie_genre, season, series,
        series_genre,
    };
    use sea_orm::{
        ColumnTrait, EntityTrait, JoinType, ModelTrait, QueryFilter, QuerySelect, RelationTrait,
    };

    let db = isolated_database().await;
    migration::Migrator::up(&db, None).await.unwrap();
    sql(&db, "INSERT INTO admin_user (id, name, password_hash) VALUES ('00000000-0000-0000-0000-000000000041', 'Admin', 'password-hash')").await;
    sql(&db, "INSERT INTO admin_session (id, admin_user_id, token_hash, csrf_token_hash, expires_at) VALUES (gen_random_uuid(), '00000000-0000-0000-0000-000000000041', 'token-hash', 'csrf-hash', CURRENT_TIMESTAMP + INTERVAL '1 day')").await;
    sql(&db, "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('00000000-0000-0000-0000-000000000021', 'video/21.mp4', 'video.mp4', 'video/mp4', 32, 'video'), ('00000000-0000-0000-0000-000000000022', 'poster/22.png', 'poster.png', 'image/png', 16, 'poster'), ('00000000-0000-0000-0000-000000000023', 'poster/23.png', 'series.png', 'image/png', 16, 'poster'), ('00000000-0000-0000-0000-000000000024', 'video/24.mp4', 'episode.mp4', 'video/mp4', 32, 'video')").await;
    sql(&db, "INSERT INTO movie (id, name, poster_asset_id, video_asset_id) VALUES ('00000000-0000-0000-0000-000000000051', 'Movie', '00000000-0000-0000-0000-000000000022', '00000000-0000-0000-0000-000000000021')").await;
    sql(&db, "INSERT INTO series (id, name, poster_asset_id) VALUES ('00000000-0000-0000-0000-000000000001', 'Series', '00000000-0000-0000-0000-000000000023')").await;
    sql(&db, "INSERT INTO season (id, series_id, number) VALUES ('00000000-0000-0000-0000-000000000011', '00000000-0000-0000-0000-000000000001', 1)").await;
    sql(&db, "INSERT INTO episode (id, season_id, number, name, video_asset_id) VALUES (gen_random_uuid(), '00000000-0000-0000-0000-000000000011', 1, 'Pilot', '00000000-0000-0000-0000-000000000024')").await;
    sql(
        &db,
        "INSERT INTO genre (id, name) VALUES ('00000000-0000-0000-0000-000000000031', 'Drama')",
    )
    .await;
    sql(&db, "INSERT INTO movie_genre (movie_id, genre_id) VALUES ('00000000-0000-0000-0000-000000000051', '00000000-0000-0000-0000-000000000031')").await;
    sql(&db, "INSERT INTO series_genre (series_id, genre_id) VALUES ('00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000031')").await;

    let movie = movie::Entity::find().one(&db).await.unwrap().unwrap();
    assert_eq!(movie.status, "draft");
    assert_eq!(movie.version, 1);
    assert!(movie.published_at.is_none() && movie.archived_at.is_none());
    assert_eq!(
        movie
            .find_related(genre::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .name,
        "Drama"
    );
    let genre = genre::Entity::find_by_id(
        "00000000-0000-0000-0000-000000000031"
            .parse::<Uuid>()
            .unwrap(),
    )
    .one(&db)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        genre
            .find_related(movie::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .id,
        movie.id
    );
    let series = genre
        .find_related(series::Entity)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        series
            .find_related(genre::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .id,
        genre.id
    );
    assert_eq!(
        movie_genre::Entity::find()
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .movie_id,
        movie.id
    );
    assert_eq!(
        series_genre::Entity::find()
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .series_id,
        series.id
    );
    let season = series
        .find_related(season::Entity)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(season.number, 1);
    assert_eq!(
        season
            .find_related(series::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .id,
        series.id
    );
    let episode = season
        .find_related(episode::Entity)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(episode.name, "Pilot");
    assert_eq!(
        episode
            .find_related(season::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .id,
        season.id
    );
    assert_eq!(
        episode
            .find_related(media_asset::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .storage_key,
        "video/24.mp4"
    );
    assert_eq!(
        series
            .find_related(media_asset::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .storage_key,
        "poster/23.png"
    );
    for (relation, purpose) in [
        (movie::Relation::PosterAsset, "poster"),
        (movie::Relation::VideoAsset, "video"),
    ] {
        let linked_movie = movie::Entity::find()
            .join(JoinType::InnerJoin, relation.def())
            .filter(media_asset::Column::Purpose.eq(purpose))
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(linked_movie.id, movie.id);
    }
    let admin = admin_user::Entity::find().one(&db).await.unwrap().unwrap();
    let session = admin
        .find_related(admin_session::Entity)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.token_hash, "token-hash");
    assert_eq!(
        session
            .find_related(admin_user::Entity)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .id,
        admin.id
    );
    db.rollback().await.unwrap();
}

/// 验证旧库升级保留视频和状态、字幕独占，以及字幕清空后的安全回退。
#[tokio::test]
async fn webvtt_subtitles_upgrade_preserves_existing_content_and_guards_downgrade() {
    let db = isolated_database().await;
    migration::Migrator::up(&db, Some(10)).await.unwrap();
    sql(&db, r#"
        INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose)
        VALUES ('10000000-0000-0000-0000-000000000021', 'movie-video', 'movie.mp4', 'video/mp4', 32, 'video'),
               ('10000000-0000-0000-0000-000000000022', 'episode-video', 'episode.mp4', 'video/mp4', 32, 'video');
        INSERT INTO movie (id, name, status, video_asset_id)
        VALUES ('20000000-0000-0000-0000-000000000021', 'Movie', 'published', '10000000-0000-0000-0000-000000000021');
        INSERT INTO series (id, name) VALUES ('30000000-0000-0000-0000-000000000021', 'Series');
        INSERT INTO season (id, series_id, number)
        VALUES ('40000000-0000-0000-0000-000000000021', '30000000-0000-0000-0000-000000000021', 1);
        INSERT INTO episode (id, season_id, number, name, status, video_asset_id)
        VALUES ('50000000-0000-0000-0000-000000000021', '40000000-0000-0000-0000-000000000021', 1, 'Episode', 'archived', '10000000-0000-0000-0000-000000000022');
    "#).await;
    migration::Migrator::up(&db, Some(1)).await.unwrap();
    for (table, status, video_id) in [
        ("movie", "published", "10000000-0000-0000-0000-000000000021"),
        (
            "episode",
            "archived",
            "10000000-0000-0000-0000-000000000022",
        ),
    ] {
        let row = db
            .query_one(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT status, video_asset_id, subtitle_asset_id FROM {table}"),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<String>("", "status").unwrap(), status);
        assert_eq!(
            row.try_get::<Uuid>("", "video_asset_id").unwrap(),
            Uuid::parse_str(video_id).unwrap()
        );
        assert_eq!(
            row.try_get::<Option<Uuid>>("", "subtitle_asset_id")
                .unwrap(),
            None
        );
    }
    sql(&db, r#"
        INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose)
        VALUES ('10000000-0000-0000-0000-000000000023', 'subtitle/10/10000000000000000000000000000023.vtt', 'movie.vtt', 'text/vtt', 32, 'subtitle');
        UPDATE movie SET subtitle_asset_id = '10000000-0000-0000-0000-000000000023';
    "#).await;
    let row = db.query_one(Statement::from_string(DbBackend::Postgres,
        "SELECT owner_kind, slot FROM media_asset_ownership WHERE asset_id = '10000000-0000-0000-0000-000000000023'"
    )).await.unwrap().unwrap();
    assert_eq!(row.try_get::<String>("", "owner_kind").unwrap(), "movie");
    assert_eq!(row.try_get::<String>("", "slot").unwrap(), "subtitle");
    rejects(
        &db,
        "UPDATE episode SET subtitle_asset_id = '10000000-0000-0000-0000-000000000023'",
        "23505",
    )
    .await;
    rejects(
        &db,
        "UPDATE movie SET subtitle_asset_id = video_asset_id",
        "23505",
    )
    .await;
    // 即使字幕解绑但仍保留资产记录，也不得丢弃回退所需的用途信息。
    sql(&db, "UPDATE movie SET subtitle_asset_id = NULL").await;
    let savepoint = db.begin().await.unwrap();
    let result = migration::Migrator::down(&savepoint, Some(1)).await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("subtitle media assets")
    );
    savepoint.rollback().await.unwrap();

    sql(&db, "DELETE FROM media_asset WHERE purpose = 'subtitle'").await;
    migration::Migrator::down(&db, Some(1)).await.unwrap();
    rejects(&db, "SELECT subtitle_asset_id FROM movie", "42703").await;
    rejects(
        &db,
        "UPDATE episode SET video_asset_id = '10000000-0000-0000-0000-000000000021'",
        "23505",
    )
    .await;
    let row = db
        .query_one(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS count FROM media_asset_ownership WHERE slot = 'video'",
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get::<i64>("", "count").unwrap(), 2);
    db.rollback().await.unwrap();
}
