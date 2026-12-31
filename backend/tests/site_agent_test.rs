use movie_harbor_api::site_agent::{AgentTool, classify_tool};

// 验证模型工具参数只允许受控片库查询和草稿提议。
#[test]
fn validates_tool_allowlist() {
    assert!(classify_tool("search_content", r#"{"name":"星际","privacy":"private"}"#).is_err());
    assert!(classify_tool("delete_movie", "{}").is_err());
    assert!(classify_tool("propose_draft", r#"{"kind":"episode","name":"测试"}"#).is_err());
    let tool = classify_tool("propose_draft", r#"{"kind":"movie","name":" 星际穿越 "}"#).unwrap();
    assert!(matches!(tool, AgentTool::Draft(_)));
}

// 验证聊天接口在解析请求或联系模型前拒绝匿名和仅持 MCP 密钥的调用。
#[tokio::test]
async fn chat_requires_browser_admin_session() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use movie_harbor_api::{
        auth::{AuthState, csrf::OriginPolicy, csrf::digest},
        site_agent,
    };
    use sea_orm::DatabaseConnection;
    use std::sync::Arc;
    use tower::ServiceExt;

    let key = "test-mcp-key";
    let router = site_agent::router(AuthState {
        db: DatabaseConnection::Disconnected,
        cookie_secure: false,
        origin_policy: OriginPolicy::new("http://localhost:8080".parse().unwrap(), false),
        trust_proxy_headers: false,
        trusted_proxy_secret_digest: None,
        mcp_api_key_digest: Some(digest(key)),
        limits: Default::default(),
        password_work: Arc::new(tokio::sync::Semaphore::new(2)),
    })
    .unwrap();

    for authorization in ["", "Bearer test-mcp-key"] {
        let response = router
            .clone()
            .oneshot(
                Request::post("/api/admin/agent/chat")
                    .header("host", "localhost:8080")
                    .header("origin", "http://localhost:8080")
                    .header("authorization", authorization)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}

// 验证所有历史入口均先检查对应的会话。
#[tokio::test]
async fn history_routes_reject_anonymous_requests() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use movie_harbor_api::{
        auth::{AuthState, csrf::OriginPolicy},
        site_agent,
    };
    use sea_orm::DatabaseConnection;
    use std::sync::Arc;
    use tower::ServiceExt;
    let router = site_agent::router(AuthState {
        db: DatabaseConnection::Disconnected,
        cookie_secure: false,
        origin_policy: OriginPolicy::new("http://localhost:8080".parse().unwrap(), false),
        trust_proxy_headers: false,
        trusted_proxy_secret_digest: None,
        mcp_api_key_digest: None,
        limits: Default::default(),
        password_work: Arc::new(tokio::sync::Semaphore::new(2)),
    })
    .unwrap();
    for path in [
        "/api/viewer/agent/history",
        "/api/admin/agent/history",
        "/api/admin/agent/audit",
        "/api/admin/agent/audit/accounts",
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::get(path)
                    .header("host", "localhost:8080")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

// 验证新增查询工具接受分页和受控详情标识，拒绝越界参数与可见性覆盖。
#[test]
fn validates_catalog_tool_calls() {
    assert!(classify_tool("list_content", "{}").is_ok());
    assert!(classify_tool("list_content", r#"{"kind":"movie","page":2}"#).is_ok());
    assert!(classify_tool("list_content", r#"{"page":0}"#).is_err());
    assert!(classify_tool("list_content", r#"{"size":0}"#).is_err());
    assert!(classify_tool("list_content", r#"{"size":100}"#).is_ok());
    assert!(classify_tool("list_content", r#"{"include_private":true}"#).is_err());
    assert!(
        classify_tool(
            "series_counts",
            r#"{"id":"00000000-0000-0000-0000-000000000001"}"#
        )
        .is_err()
    );
    assert!(
        classify_tool(
            "content_details",
            r#"{"kind":"series","id":"00000000-0000-0000-0000-000000000001"}"#
        )
        .is_err()
    );
    assert!(classify_tool("content_details", r#"{"kind":"all","id":"unknown"}"#).is_err());
    assert!(classify_tool("series_counts", r#"{"name":"私密剧集"}"#).is_ok());
    assert!(classify_tool("content_details", r#"{"kind":"movie","name":"私密电影"}"#).is_ok());
    assert!(classify_tool("content_details", r#"{"kind":"movie","name":"   "}"#).is_err());
    assert!(classify_tool("series_counts", "{}").is_err());
    assert!(
        classify_tool(
            "series_counts",
            r#"{"name":"私密剧集","id":"00000000-0000-0000-0000-000000000001"}"#
        )
        .is_err()
    );
}

// 验证本地影片计数工具接受公开、私密和合计范围，并拒绝绕过发布规则的参数。
#[test]
fn validates_local_catalog_count_tool() {
    assert!(classify_tool("count_content", r#"{"privacy":"private"}"#).is_ok());
    assert!(classify_tool("count_content", r#"{"privacy":"public","kind":"movie"}"#).is_ok());
    assert!(classify_tool("count_content", r#"{"privacy":"all","kind":"series"}"#).is_ok());
    assert!(classify_tool("count_content", "{}").is_ok());
    assert!(classify_tool("count_content", r#"{"privacy":"any"}"#).is_err());
    assert!(classify_tool("count_content", r#"{"kind":"episode"}"#).is_err());
    assert!(classify_tool("count_content", r#"{"include_drafts":true}"#).is_err());
}

// 搜索动作只能表达受控的筛选变更、翻批、序号引用或澄清。
#[test]
fn validates_catalog_search_actions() {
    assert!(classify_tool("catalog_search", r#"{"action":"start","patch":{"kind":"movie","genres":["科幻"],"max_duration_minutes":120,"size":3}}"#).is_ok());
    assert!(classify_tool("catalog_search", r#"{"action":"refine","patch":{"min_duration_minutes":null,"max_duration_minutes":null,"year_min":2020}}"#).is_ok());
    assert!(classify_tool("catalog_search", r#"{"action":"next"}"#).is_ok());
    assert!(classify_tool("catalog_search", r#"{"action":"detail","position":2}"#).is_ok());
    assert!(classify_tool("catalog_search", r#"{"action":"clarify"}"#).is_ok());
    for arguments in [
        r#"{"action":"start","patch":{"sql":"SELECT * FROM movie"}}"#,
        r#"{"action":"start","patch":{"id":"00000000-0000-0000-0000-000000000001"}}"#,
        r#"{"action":"start","patch":{"page":2}}"#,
        r#"{"action":"start","patch":{"visibility":"any"}}"#,
        r#"{"action":"start","patch":{"size":0}}"#,
        r#"{"action":"start","patch":{"year_min":0}}"#,
        r#"{"action":"start","patch":{"year_max":10000}}"#,
        r#"{"action":"start","patch":{"max_duration_minutes":0}}"#,
        r#"{"action":"detail","position":0}"#,
        r#"{"action":"next","patch":{}}"#,
        r#"{"action":"refine"}"#,
    ] {
        assert!(
            classify_tool("catalog_search", arguments).is_err(),
            "{arguments}"
        );
    }
    assert!(classify_tool("list_content_names", "{}").is_err());
}
