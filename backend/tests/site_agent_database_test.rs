use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use movie_harbor_api::{
    auth::{self, AuthState, csrf::OriginPolicy},
    entities::{admin_user, viewer_user},
    site_agent, viewer_auth,
};
use sea_orm::{ConnectionTrait, EntityTrait, PaginatorTrait};
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

mod support;

// 在真实 PostgreSQL 上验证归属约束和会话隔离，以及管理员跨账号读取历史。
#[tokio::test]
async fn agent_turns_are_owned_and_auditable() {
    let db = support::TestDatabase::migrated("agent_turns").await;
    db.execute_unprepared(
        r#"
        INSERT INTO admin_user (id, name, password_hash) VALUES
          ('00000000-0000-0000-0000-000000000001', 'Admin', 'unused');
        INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES
          ('00000000-0000-0000-0000-000000000001', 'Alice', 'alice', 'unused'),
          ('00000000-0000-0000-0000-000000000002', 'Bob', 'bob', 'unused');
        INSERT INTO agent_turn (admin_id, prompt, reply) VALUES
          ('00000000-0000-0000-0000-000000000001', 'admin question', 'admin answer');
        INSERT INTO agent_turn (viewer_id, prompt, reply) VALUES
          ('00000000-0000-0000-0000-000000000001', 'alice question', 'alice answer'),
          ('00000000-0000-0000-0000-000000000002', 'bob question', 'bob answer');
    "#,
    )
    .await
    .unwrap();
    assert!(
        db.execute_unprepared("INSERT INTO agent_turn (prompt, reply) VALUES ('orphan', 'reply')")
            .await
            .is_err()
    );
    let admin = admin_user::Entity::find().one(&*db).await.unwrap().unwrap();
    let alice = viewer_user::Entity::find_by_id(admin.id)
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    let alice_token = viewer_auth::session::create(&*db, &alice)
        .await
        .ok()
        .unwrap();
    let admin_token = auth::session::create(&*db, &admin).await.ok().unwrap();
    let app = site_agent::router(AuthState {
        db: db.connection(),
        cookie_secure: false,
        origin_policy: OriginPolicy::new("http://localhost:8080".parse().unwrap(), false),
        trust_proxy_headers: false,
        trusted_proxy_secret_digest: None,
        mcp_api_key_digest: None,
        limits: Default::default(),
        password_work: Arc::new(tokio::sync::Semaphore::new(2)),
    })
    .unwrap();

    let alice_cookie = format!("mh_viewer_session={alice_token}");
    let admin_cookie = format!("mh_session={admin_token}");
    let (status, result) = read(&app, "/api/viewer/agent/history", &alice_cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["prompt"], "alice question");
    assert!(result.get("active_search").is_none());
    let (_, supplied) = read(
        &app,
        "/api/viewer/agent/history?search_turn_id=1",
        &alice_cookie,
    )
    .await;
    assert_eq!(
        supplied["search_notice"],
        "这批搜索结果已不可用，请重新搜索。"
    );
    let (_, other) = read(
        &app,
        "/api/viewer/agent/history?search_turn_id=unavailable",
        &alice_cookie,
    )
    .await;
    assert_eq!(other["search_notice"], supplied["search_notice"]);
    let (status, _) = read(&app, "/api/admin/agent/audit", &alice_cookie).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, result) = read(&app, "/api/admin/agent/history", &admin_cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["prompt"], "admin question");
    let (status, result) = read(&app, "/api/admin/agent/audit", &admin_cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["items"].as_array().unwrap().len(), 3);

    // 同一 UUID 可以出现在两种账号中，聚合和查询必须同时区分角色。
    let accounts_path = "/api/admin/agent/audit/accounts";
    let (status, _) = read(&app, accounts_path, &alice_cookie).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, accounts) = read(&app, accounts_path, &admin_cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(accounts.as_array().unwrap().len(), 3);
    assert_eq!(accounts[0]["account"], "Bob");
    assert_eq!(accounts[1]["account"], "Alice");
    assert_eq!(accounts[2]["account"], "Admin");
    assert_eq!(accounts[1]["id"], accounts[2]["id"]);
    assert_eq!(accounts[1]["account_role"], "viewer");
    assert_eq!(accounts[1]["turn_count"], 1);
    assert_eq!(accounts[2]["account_role"], "admin");

    let alice_history = format!(
        "/api/admin/agent/audit?account_id={}&account_role=viewer",
        alice.id
    );
    let (status, result) = read(&app, &alice_history, &admin_cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["prompt"], "alice question");

    let (status, _) = read(
        &app,
        "/api/admin/agent/audit?account_role=viewer",
        &admin_cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 模拟浏览器 UTC+08:00 的日期边界，验证结束日完整包含、账号隔离及筛选后分页。
    db.execute_unprepared(
        r#"
        INSERT INTO agent_turn (viewer_id, prompt, reply, created_at) VALUES
          ('00000000-0000-0000-0000-000000000001', 'before range', 'reply', '2000-11-15T15:59:59Z'),
          ('00000000-0000-0000-0000-000000000001', 'inclusive start', 'reply', '2000-11-15T16:00:00Z'),
          ('00000000-0000-0000-0000-000000000001', 'exclusive end', 'reply', '2000-11-16T16:00:00Z'),
          ('00000000-0000-0000-0000-000000000002', 'another viewer', 'reply', '2000-11-16T10:00:00Z');
        INSERT INTO agent_turn (viewer_id, prompt, reply, created_at)
          SELECT '00000000-0000-0000-0000-000000000001', 'inside range', 'reply', '2000-11-16T15:59:59Z'
          FROM generate_series(1, 20);
        "#,
    )
    .await
    .unwrap();
    let filtered =
        format!("{alice_history}&start_at=2000-11-15T16:00:00Z&end_before=2000-11-16T16:00:00Z");
    let (status, page) = read(&app, &filtered, &admin_cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 21);
    assert_eq!(page["items"].as_array().unwrap().len(), 20);
    assert!(
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["prompt"] == "inside range")
    );
    let next = page["next"].as_str().unwrap();
    let (status, page) = read(&app, &format!("{filtered}&before={next}"), &admin_cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 21);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["prompt"], "inclusive start");
    assert!(page["next"].is_null());

    let (status, page) = read(
        &app,
        &format!("{alice_history}&end_before=2000-11-15T16:00:00Z"),
        &admin_cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["prompt"], "before range");
    let (status, _) = read(
        &app,
        &format!("{alice_history}&start_at=2000-11-17T00:00:00Z&end_before=2000-11-16T00:00:00Z"),
        &admin_cookie,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// 通过真实路由读取历史，业务拒绝时保留状态用于断言。
async fn read(router: &Router, uri: &str, cookie: &str) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            Request::get(uri)
                .header("host", "localhost:8080")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    if uri.contains("/agent/history") && status == StatusCode::OK {
        assert_eq!(response.headers()["cache-control"], "private, no-store");
    }
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

// 新迁移保留升级前的原始文本和所有权，回滚有快照时拒绝丢失历史结构。
#[tokio::test]
async fn agent_search_snapshot_migration_preserves_history() {
    use sea_orm_migration::MigratorTrait;

    let db = support::TestDatabase::at_migration("agent_search_migration", Some(12)).await;
    db.execute_unprepared(
        "INSERT INTO admin_user (id, name, password_hash) VALUES ('00000000-0000-0000-0000-000000000001', 'Owner', 'unused');
         INSERT INTO agent_turn (admin_id, prompt, reply, local_reply) VALUES ('00000000-0000-0000-0000-000000000001', 'Old question', 'Old reply', 'Old local reply');",
    )
    .await
    .unwrap();
    migration::Migrator::up(&*db, Some(1)).await.unwrap();
    db.execute_unprepared("UPDATE agent_turn SET search_snapshot = NULL WHERE prompt = 'Old question' AND reply = 'Old reply' AND local_reply = 'Old local reply'")
        .await
        .map(|result| assert_eq!(result.rows_affected(), 1))
        .unwrap();
    assert!(
        db.execute_unprepared("UPDATE agent_turn SET admin_id = NULL")
            .await
            .is_err()
    );
    db.execute_unprepared(r#"UPDATE agent_turn SET search_snapshot = '{"version":1}'"#)
        .await
        .unwrap();
    assert!(migration::Migrator::down(&*db, Some(1)).await.is_err());
    db.execute_unprepared("UPDATE agent_turn SET search_snapshot = NULL")
        .await
        .unwrap();
    migration::Migrator::down(&*db, Some(1)).await.unwrap();
    assert!(
        db.execute_unprepared("SELECT search_snapshot FROM agent_turn")
            .await
            .is_err()
    );
    assert_eq!(
        db.execute_unprepared(
            "UPDATE agent_turn SET prompt = prompt WHERE local_reply = 'Old local reply'"
        )
        .await
        .unwrap()
        .rows_affected(),
        1
    );
    migration::Migrator::up(&*db, Some(1)).await.unwrap();
    db.execute_unprepared("SELECT search_snapshot FROM agent_turn")
        .await
        .unwrap();
}

// 构造历史快照和真实媒体归属，验证会话隔离、并行标签页的序号及归档后的恢复。
#[tokio::test]
async fn agent_search_anchors_are_account_scoped_and_restore_current_cards() {
    let db = support::TestDatabase::migrated("agent_search_history").await;
    db.execute_unprepared(r#"
INSERT INTO admin_user (id, name, password_hash) VALUES
('00000000-0000-0000-0000-000000000001', 'Same', 'unused');
INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES
('00000000-0000-0000-0000-000000000001', 'Same', 'same', 'unused'),
('00000000-0000-0000-0000-000000000002', 'Other', 'other', 'unused');
INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose)
SELECT hash::uuid, 'video/' || left(hash, 2) || '/' || hash || '.mp4', 'video.mp4', 'video/mp4', 1, 'video'
FROM (SELECT lpad(n::text, 32, 'b') AS hash FROM generate_series(1, 4) n) fixture;
INSERT INTO movie (id, name, synopsis, year, status, published_at, video_asset_id, is_private) VALUES
('90000000-0000-0000-0000-000000000001', '私密一', '第一条简介', 2020, 'published', '2026-02-01', 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbb1', true),
('90000000-0000-0000-0000-000000000002', '将归档的私密电影', '第二条简介', 2019, 'published', '2026-01-01', 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbb2', true);
INSERT INTO series (id, name, status, published_at) VALUES
('91000000-0000-0000-0000-000000000001', '剧集三', 'published', '2026-04-01');
INSERT INTO season (id, series_id, number) VALUES
('91000000-0000-0000-0000-000000000002', '91000000-0000-0000-0000-000000000001', 1);
INSERT INTO episode (id, season_id, number, name, status, published_at, video_asset_id) VALUES
('91000000-0000-0000-0000-000000000003', '91000000-0000-0000-0000-000000000002', 1, '将归档的第一集', 'published', '2026-04-01', 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbb3'),
('91000000-0000-0000-0000-000000000004', '91000000-0000-0000-0000-000000000002', 2, '下一集', 'published', '2026-04-01', 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbb4');
INSERT INTO agent_turn (id, admin_id, viewer_id, prompt, reply, search_snapshot) OVERRIDING SYSTEM VALUE
SELECT turn.id, turn.admin_id::uuid, turn.viewer_id::uuid, '查询成功', '已找到符合条件的影片。',
       jsonb_build_object('version', 1, 'page', 1, 'total', jsonb_array_length(turn.refs::jsonb),
       'refs', turn.refs::jsonb, 'criteria', '{"kind":"all","genres":[],"genre_match":"any","visibility":"all","sort":"recent","size":5}'::jsonb)
FROM (VALUES
    (900, '00000000-0000-0000-0000-000000000001', NULL, '[{"movie":"90000000-0000-0000-0000-000000000002"}]'),
    (901, NULL, '00000000-0000-0000-0000-000000000001', '[{"movie":"90000000-0000-0000-0000-000000000001"},{"movie":"90000000-0000-0000-0000-000000000002"},{"series":"91000000-0000-0000-0000-000000000001"}]'),
    (902, NULL, '00000000-0000-0000-0000-000000000001', '[{"movie":"90000000-0000-0000-0000-000000000002"},{"movie":"90000000-0000-0000-0000-000000000001"}]'),
    (903, NULL, '00000000-0000-0000-0000-000000000002', '[{"movie":"90000000-0000-0000-0000-000000000001"}]')
) AS turn(id, admin_id, viewer_id, refs);
INSERT INTO agent_turn (id, viewer_id, prompt, reply) OVERRIDING SYSTEM VALUE VALUES
(890, '00000000-0000-0000-0000-000000000001', '旧消息', '旧版本回复');
INSERT INTO agent_turn (id, viewer_id, prompt, reply, search_snapshot) OVERRIDING SYSTEM VALUE VALUES
(880, '00000000-0000-0000-0000-000000000001', '旧格式结果', '旧格式结果', '{"version":9}'),
(881, '00000000-0000-0000-0000-000000000001', '错误结构结果', '错误结构结果', '{"version":1,"page":0}');
"#).await.unwrap();

    let admin = admin_user::Entity::find().one(&*db).await.unwrap().unwrap();
    let viewer = viewer_user::Entity::find_by_id(admin.id)
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    let viewer_token = viewer_auth::session::create(&*db, &viewer)
        .await
        .ok()
        .unwrap();
    let admin_token = auth::session::create(&*db, &admin).await.ok().unwrap();
    let app = site_agent::router(AuthState {
        db: db.connection(),
        cookie_secure: false,
        origin_policy: OriginPolicy::new("http://localhost:8080".parse().unwrap(), false),
        trust_proxy_headers: false,
        trusted_proxy_secret_digest: None,
        mcp_api_key_digest: None,
        limits: Default::default(),
        password_work: Arc::new(tokio::sync::Semaphore::new(2)),
    })
    .unwrap();
    let viewer_cookie = format!("mh_viewer_session={viewer_token}");
    let admin_cookie = format!("mh_session={admin_token}");
    let viewer_history = "/api/viewer/agent/history";
    let (_, latest) = read(&app, viewer_history, &viewer_cookie).await;
    assert_eq!(latest["active_search"]["turn_id"], "902");
    let (_, explicit) = read(
        &app,
        &format!("{viewer_history}?search_turn_id=901"),
        &viewer_cookie,
    )
    .await;
    assert_eq!(
        explicit["active_search"]["cards"][2]["playback"]["episode_id"],
        "91000000-0000-0000-0000-000000000003"
    );
    assert_eq!(explicit["active_search"]["total"], 3);
    assert_eq!(explicit["items"][1]["search"], explicit["active_search"]);
    assert_eq!(explicit["items"][2]["reply"], "旧版本回复");
    assert!(explicit["items"][2].get("search").is_none());
    let (_, admin_latest) = read(&app, "/api/admin/agent/history", &admin_cookie).await;
    assert_eq!(admin_latest["active_search"]["turn_id"], "900");
    let (_, audit) = read(&app, "/api/admin/agent/audit", &admin_cookie).await;
    assert!(
        audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|turn| turn.get("search").is_none())
    );
    let (_, old_page) = read(
        &app,
        &format!("{viewer_history}?before=902&search_turn_id=900"),
        &viewer_cookie,
    )
    .await;
    assert!(old_page.get("active_search").is_none());
    assert!(old_page.get("search_notice").is_none());
    assert_eq!(old_page["items"][0]["search"]["turn_id"], "901");
    assert_eq!(old_page["items"][1]["reply"], "旧版本回复");

    // 同一账号开两个标签页，交错请求各自查找当时的第二项。
    let a = post_chat(
        &app,
        &viewer_cookie,
        &viewer_token,
        serde_json::json!({"message":"第二部讲什么？","search_turn_id":"901"}),
    );
    let b = post_chat(
        &app,
        &viewer_cookie,
        &viewer_token,
        serde_json::json!({"message":"第二部讲什么？","search_turn_id":"902"}),
    );
    let (a, b) = tokio::join!(a, b);
    assert!(a["reply"].as_str().unwrap().contains("第二条简介"));
    assert!(b["reply"].as_str().unwrap().contains("第一条简介"));
    assert!(a.get("search").is_none() && b.get("search").is_none());
    let legacy = post_chat(
        &app,
        &viewer_cookie,
        &viewer_token,
        serde_json::json!({"message":"再来一些"}),
    )
    .await;
    assert!(legacy["reply"].as_str().unwrap().contains("请先搜索"));
    assert!(legacy.get("search_notice").is_none());

    for bad in ["900", "903", "890", "880", "881", "9999", "not-a-turn"] {
        let (_, history) = read(
            &app,
            &format!("{viewer_history}?search_turn_id={bad}"),
            &viewer_cookie,
        )
        .await;
        assert_eq!(
            history["search_notice"],
            "这批搜索结果已不可用，请重新搜索。"
        );
        assert!(history.get("active_search").is_none());
        let rejected = post_chat(
            &app,
            &viewer_cookie,
            &viewer_token,
            serde_json::json!({"message":"第二部讲什么？","search_turn_id":bad}),
        )
        .await;
        assert_eq!(rejected["search_notice"], history["search_notice"]);
        assert_eq!(rejected["reply"], rejected["search_notice"]);
        assert!(rejected.get("search").is_none());
    }

    db.execute_unprepared(
        "UPDATE movie SET status='archived' WHERE name='将归档的私密电影';
         UPDATE episode SET status='archived' WHERE name='将归档的第一集'",
    )
    .await
    .unwrap();
    let (_, recovered) = read(
        &app,
        &format!("{viewer_history}?search_turn_id=901"),
        &viewer_cookie,
    )
    .await;
    let cards = recovered["active_search"]["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 3);
    assert_eq!(cards[0]["name"], "私密一");
    assert!(cards[1].is_null());
    assert_eq!(cards[2]["name"], "剧集三");
    assert_eq!(
        cards[2]["playback"]["episode_id"],
        "91000000-0000-0000-0000-000000000004"
    );
    assert!(recovered["active_search"].get("total").is_none());
    assert!(!recovered.to_string().contains("将归档的私密电影"));
    let unavailable = post_chat(
        &app,
        &viewer_cookie,
        &viewer_token,
        serde_json::json!({"message":"第二部讲什么？","search_turn_id":"901"}),
    )
    .await;
    assert_eq!(unavailable["reply"], "影片已不可用。");
    assert!(unavailable.get("search").is_none());
    let remaining = post_chat(
        &app,
        &viewer_cookie,
        &viewer_token,
        serde_json::json!({"message":"第三部讲什么？","search_turn_id":"901"}),
    )
    .await;
    assert!(remaining["reply"].as_str().unwrap().contains("剧集三"));

    // 超过一页当前历史的未知/损坏快照仍不应遮盖上一条可恢复锚点。
    db.execute_unprepared(
        r#"INSERT INTO agent_turn (id, viewer_id, prompt, reply, search_snapshot) OVERRIDING SYSTEM VALUE
        SELECT id, '00000000-0000-0000-0000-000000000001', '不能恢复的查询', '不能恢复的查询',
               CASE WHEN id % 2 = 0 THEN '{"version":9}'::jsonb ELSE '{"version":1,"page":0}'::jsonb END
        FROM generate_series(1001, 1025) id;"#,
    )
    .await
    .unwrap();
    let (_, default_recovered) = read(&app, viewer_history, &viewer_cookie).await;
    assert_eq!(default_recovered["active_search"]["turn_id"], "902");
    assert!(
        default_recovered["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|turn| turn.get("search").is_none())
    );
    let (_, explicit_invalid) = read(
        &app,
        &format!("{viewer_history}?search_turn_id=1025"),
        &viewer_cookie,
    )
    .await;
    assert!(explicit_invalid.get("active_search").is_none());
    assert_eq!(
        explicit_invalid["search_notice"],
        "这批搜索结果已不可用，请重新搜索。"
    );
}

// 模拟会话校验后发生 Cookie 切换，普通用户的历史与聊天都拒绝旧页面身份。
#[tokio::test]
async fn viewer_agent_requests_bind_to_the_authenticated_account() {
    let db = support::TestDatabase::migrated("agent_viewer_request_binding").await;
    db.execute_unprepared(
        r#"
        INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES
          ('00000000-0000-0000-0000-000000000001', 'Alice', 'alice', 'unused'),
          ('00000000-0000-0000-0000-000000000002', 'Bob', 'bob', 'unused');
        INSERT INTO agent_turn (viewer_id, prompt, reply) VALUES
          ('00000000-0000-0000-0000-000000000002', 'Bob 的私密历史', '只能由 Bob 读取');
        "#,
    )
    .await
    .unwrap();
    let bob = viewer_user::Entity::find_by_id(
        "00000000-0000-0000-0000-000000000002"
            .parse::<uuid::Uuid>()
            .unwrap(),
    )
    .one(&*db)
    .await
    .unwrap()
    .unwrap();
    let token = viewer_auth::session::create(&*db, &bob).await.ok().unwrap();
    let cookie = format!("mh_viewer_session={token}");
    let app = site_agent::router(AuthState {
        db: db.connection(),
        cookie_secure: false,
        origin_policy: OriginPolicy::new("http://localhost:8080".parse().unwrap(), false),
        trust_proxy_headers: false,
        trusted_proxy_secret_digest: None,
        mcp_api_key_digest: None,
        limits: Default::default(),
        password_work: Arc::new(tokio::sync::Semaphore::new(2)),
    })
    .unwrap();
    let history_path = "/api/viewer/agent/history";

    // 旧客户端可省略身份头，匹配的浏览器也必须读取到自己的历史。
    for hint in [None, Some(bob.id.to_string())] {
        let mut request = Request::get(history_path)
            .header("host", "localhost:8080")
            .header("cookie", &cookie);
        if let Some(hint) = hint {
            request = request.header("x-mh-agent-viewer-id", hint);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(
            std::str::from_utf8(&bytes)
                .unwrap()
                .contains("Bob 的私密历史")
        );
    }

    // 即使 Cookie 与 CSRF 已切换到 Bob，Alice 的旧页面也不能查询或保存 Bob 的对话。
    for hints in [
        vec!["00000000-0000-0000-0000-000000000001"],
        vec!["invalid"],
        vec![
            "00000000-0000-0000-0000-000000000002",
            "00000000-0000-0000-0000-000000000001",
        ],
    ] {
        for (method, path, body, csrf) in [
            ("GET", history_path, "", String::new()),
            (
                "POST",
                "/api/viewer/agent/chat",
                r#"{"message":"列出私密电影"}"#,
                auth::csrf::token(&token),
            ),
            (
                "POST",
                "/api/viewer/agent/chat",
                r#"{"message":"哪部适合晚上看？"}"#,
                auth::csrf::token(&token),
            ),
            (
                "POST",
                "/api/viewer/agent/chat",
                r#"{"message":"列出私密电影"}"#,
                "stale-csrf".into(),
            ),
        ] {
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header("host", "localhost:8080")
                .header("origin", "http://localhost:8080")
                .header("cookie", &cookie)
                .header("x-csrf-token", csrf)
                .header("content-type", "application/json");
            for hint in &hints {
                request = request.header("x-mh-agent-viewer-id", *hint);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::from(body)).unwrap())
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {hints:?}"
            );
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            assert!(
                !std::str::from_utf8(&bytes)
                    .unwrap()
                    .contains("Bob 的私密历史")
            );
        }
    }
    assert_eq!(
        movie_harbor_api::entities::agent_turn::Entity::find()
            .count(&*db)
            .await
            .unwrap(),
        1
    );
}

// 通过经过会话与 CSRF 校验的聊天路由提交请求，并检验每条个人响应的缓存边界。
async fn post_chat(router: &Router, cookie: &str, token: &str, request: Value) -> Value {
    let response = router
        .clone()
        .oneshot(
            Request::post("/api/viewer/agent/chat")
                .header("host", "localhost:8080")
                .header("origin", "http://localhost:8080")
                .header("cookie", cookie)
                .header("x-csrf-token", auth::csrf::token(token))
                .header("content-type", "application/json")
                .body(Body::from(request.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}
