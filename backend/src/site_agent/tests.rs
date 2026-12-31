use super::*;
use axum::{extract::State, routing::post};
use sea_orm::ConnectionTrait;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Mutex};

#[path = "../../tests/support/mod.rs"]
mod support;

// 根据队列返回模型工具调用，并记录收到的每次请求，供测试核对外发内容。
async fn model(
    State(calls): State<Arc<Mutex<Vec<Value>>>>,
    Json(request): Json<Value>,
) -> Json<Value> {
    let mut calls = calls.lock().await;
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(request["model"], "deepseek-flash");
    assert_eq!(request["thinking"], json!({"type":"disabled"}));
    assert_eq!(request["max_tokens"], 1200);
    assert_eq!(messages[0]["role"], "system");
    let last = messages.last().unwrap();
    assert_eq!(last["role"], "user");
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["role"] == "user")
            .count(),
        1
    );
    assert!(
        messages
            .iter()
            .all(|message| message["role"] != "assistant" && message["role"] != "tool")
    );
    let (name, arguments) = match calls.len() {
        0 => ("search_content", json!({"name":"验收"})),
        1 => ("list_content", json!({})),
        2 => ("content_details", json!({"name":"验收私片"})),
        3 => ("series_counts", json!({"name":"验收私剧"})),
        4 => ("list_content", json!({"private_only":true})),
        5 => ("search_content", json!({"name":"验收"})),
        6 => ("count_content", json!({"privacy":"private"})),
        7 => ("count_content", json!({"privacy":"public","kind":"movie"})),
        8 => ("count_content", json!({})),
        9 => ("count_content", json!({"privacy":"public","kind":"series"})),
        10 => (
            "count_content",
            json!({"privacy":"private","kind":"series"}),
        ),
        11 | 12 => (
            "propose_draft",
            json!({"kind":"movie","name":" 待确认草稿 "}),
        ),
        _ => panic!("片库查询结果不应触发额外的模型请求"),
    };
    calls.push(request);
    Json(json!({"choices":[{"message":{
        "content":null,
        "tool_calls":[{"id":"call_test","type":"function","function":{"name":name,"arguments":arguments.to_string()}}]
    }}]}))
}

// 使用隔离数据库和回环模型服务，验证本地查询、本地计数和旧正文均不会外发。
#[tokio::test]
async fn catalog_counts_and_results_stay_local() {
    let db = support::TestDatabase::migrated("agent_private_catalog").await;
    db.execute_unprepared(
        r#"
INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES
('69500000-0000-0000-0000-000000000001', 'Viewer', 'viewer', 'unused');
INSERT INTO admin_user (id, name, password_hash) VALUES
('69500000-0000-0000-0000-000000000002', 'Admin', 'unused');
INSERT INTO movie (id, name, synopsis, is_private, status, published_at) VALUES
('69000000-0000-0000-0000-000000000001', '验收公片', '公开简介', false, 'published', '2026-01-01'),
('69000000-0000-0000-0000-000000000002', '验收私片', '仅限本机的私密简介', true, 'published', '2026-01-02'),
('69000000-0000-0000-0000-000000000003', '验收私密草稿', '', true, 'draft', NULL),
('69000000-0000-0000-0000-000000000004', '验收已归档', '', true, 'archived', '2026-01-03');
INSERT INTO series (id, name, synopsis, is_private, status, published_at) VALUES
('69100000-0000-0000-0000-000000000001', '验收私剧', '', true, 'published', '2026-01-02');
INSERT INTO season (id, series_id, number) VALUES
('69200000-0000-0000-0000-000000000001', '69100000-0000-0000-0000-000000000001', 1);
INSERT INTO episode (id, season_id, number, name, status, published_at) VALUES
('69300000-0000-0000-0000-000000000001', '69200000-0000-0000-0000-000000000001', 1, '已发布单集', 'published', '2026-01-01'),
('69300000-0000-0000-0000-000000000002', '69200000-0000-0000-0000-000000000001', 2, '草稿单集', 'draft', NULL);
INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose)
SELECT hash::uuid, 'video/' || left(hash, 2) || '/' || hash || '.mp4', 'video.mp4', 'video/mp4', 1, 'video'
FROM (SELECT lpad(n::text, 32, 'e') AS hash FROM generate_series(1, 3) n) assets;
UPDATE movie SET video_asset_id = 'eeeeeeee-eeee-eeee-eeee-eeeeeeeeeee1' WHERE name = '验收公片';
UPDATE movie SET video_asset_id = 'eeeeeeee-eeee-eeee-eeee-eeeeeeeeeee2' WHERE name = '验收私片';
UPDATE episode SET video_asset_id = 'eeeeeeee-eeee-eeee-eeee-eeeeeeeeeee3' WHERE name = '已发布单集';
"#,
    )
    .await
    .unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/chat", post(model))
        .with_state(calls.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let state = AgentState {
        db: db.connection(),
        client: deepseek::client().unwrap(),
        api_key: Some(Arc::from("test-key")),
        capacity: Arc::new(Semaphore::new(1)),
        model_endpoint: Some(endpoint),
    };
    let viewer = Owner::Viewer("69500000-0000-0000-0000-000000000001".parse().unwrap());
    let admin = Owner::Admin("69500000-0000-0000-0000-000000000002".parse().unwrap());

    // 连续调用让测试同时覆盖第一次工具调用与后续历史重放。
    for (owner, prompt, expected, excluded) in [
        (viewer, "搜索影片", "验收私片", "验收私密草稿"),
        (viewer, "显示片库", "验收公片", "验收已归档"),
        (viewer, "影片详情", "仅限本机的私密简介", "验收私密草稿"),
        (viewer, "季集数", "共 1 季，1 集", "草稿单集"),
        (viewer, "只看私密片单", "验收私剧", "验收公片"),
        (admin, "后台搜索", "验收私密草稿", "仅限本机的私密简介"),
    ] {
        let response = chat(
            &state,
            owner,
            ChatRequest {
                message: prompt.to_owned(),
                search_turn_id: None,
            },
        )
        .await
        .unwrap();
        let payload = serde_json::to_string(&response.0).unwrap();
        assert!(payload.contains(expected), "{payload}");
        assert!(!payload.contains(excluded), "{payload}");
    }
    let saved = history(&*db, Some(viewer), None, 20, HistoryDates::default())
        .await
        .unwrap();
    assert_eq!(saved.items[2].reply, "已在站点显示影片查询结果。");
    assert!(
        serde_json::to_value(saved).unwrap()["items"][2]
            .get("model_reply")
            .is_none()
    );
    for (owner, prompt, expected) in [
        (viewer, "私密影片有多少部？", "私密 2 部。"),
        (viewer, "公开电影有多少部？", "公开 1 部。"),
        (
            viewer,
            "公开和私密影片分别有多少部？",
            "合计 3 部，公开 1 部，私密 2 部。",
        ),
        (viewer, "公开剧集有多少部？", "公开 0 部。"),
        (admin, "私密剧集有多少部？", "私密 1 部。"),
    ] {
        let response = chat(
            &state,
            owner,
            ChatRequest {
                message: prompt.to_owned(),
                search_turn_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(response.reply, expected);
    }
    let proposed = ask_search(&state, admin, "提议新建电影草稿", None)
        .await
        .unwrap();
    assert_eq!(
        proposed["draft"],
        json!({"kind":"movie","name":"待确认草稿"})
    );
    let rejected = ask_search(&state, viewer, "提议新建电影草稿", None)
        .await
        .unwrap();
    assert!(rejected.get("draft").is_none());
    let calls = calls.lock().await;
    assert_eq!(calls.len(), 13);
    assert!(
        calls[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "count_content")
    );
    // 校验模型看到的参数约束和管理工具可见性，防止类型序列化改变协议。
    let declarations = calls[0]["tools"].as_array().unwrap();
    let list = declarations
        .iter()
        .find(|tool| tool["function"]["name"] == "list_content")
        .unwrap();
    assert_eq!(list["type"], "function");
    assert_eq!(
        list["function"]["parameters"],
        json!({
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["movie", "series"]},
                "page": {"type": "integer", "minimum": 1, "maximum": 1_000_000},
                "size": {"type": "integer", "minimum": 1, "maximum": u64::MAX},
                "private_only": {"type": "boolean"}
            },
            "additionalProperties": false
        })
    );
    assert!(
        declarations
            .iter()
            .all(|tool| tool["function"]["name"] != "propose_draft")
    );
    let admin_draft = calls[5]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "propose_draft")
        .unwrap();
    assert_eq!(
        admin_draft["function"]["parameters"]["required"],
        json!(["kind", "name"])
    );
    for request in calls.iter() {
        let payload = serde_json::to_string(&request["messages"]).unwrap();
        for secret in [
            "验收私片",
            "验收私剧",
            "仅限本机的私密简介",
            "私密 2 部",
            "69000000-0000-0000-0000-000000000002",
        ] {
            assert!(!payload.contains(secret), "模型请求包含片库资料 {secret}");
        }
    }
    assert!(!calls[2].to_string().contains("page=1"));
    drop(calls);
    // 明确请求私密片单时，后端直接按权限查库，不依赖模型选择工具或补齐筛选参数。
    let local_only = AgentState {
        api_key: None,
        ..state
    };
    for (owner, prompt, include_series) in [
        (viewer, "请列出私密影片。", true),
        (admin, "私密电影列表", false),
        (viewer, "有哪些私密电影？", false),
    ] {
        let response = chat(
            &local_only,
            owner,
            ChatRequest {
                message: prompt.to_owned(),
                search_turn_id: None,
            },
        )
        .await;
        let payload = serde_json::to_value(response.unwrap().0).unwrap();
        assert_eq!(payload["search"]["turn_id"], payload["id"]);
        assert_eq!(payload["search"]["size"], 5);
        let cards = payload["search"]["cards"].to_string();
        assert!(cards.contains("验收私片"));
        assert_eq!(cards.contains("验收私剧"), include_series);
        assert!(!cards.contains("验收公片"));
        assert!(!cards.contains("验收私密草稿"));
    }
    let response = chat(
        &local_only,
        viewer,
        ChatRequest {
            message: "有多少部私密影片？".to_owned(),
            search_turn_id: None,
        },
    )
    .await;
    assert_eq!(response.err(), Some(StatusCode::SERVICE_UNAVAILABLE));

    server.abort();
}

// 模拟 DeepSeek 返回畸形工具字段，验证类型不符时拒绝将正文误当成正常答复。
#[tokio::test]
async fn malformed_tool_calls_are_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/chat",
        post(|| async {
            Json(json!({"choices": [{"message": {
                "content": "不应显示的回复",
                "tool_calls": {"id": "不是数组"}
            }}]}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let state = AgentState {
        db: DatabaseConnection::Disconnected,
        client: deepseek::client().unwrap(),
        api_key: None,
        capacity: Arc::new(Semaphore::new(1)),
        model_endpoint: Some(endpoint),
    };
    let status = request_model(&state, "test-key", &[], &[]).await.err();
    assert_eq!(status, Some(StatusCode::BAD_GATEWAY));
    server.abort();
}

// 用合法 JSON 填满指定字节数，验证限制取决于 HTTP 响应体大小而非 JSON 解析结果。
fn padded_response(size: usize) -> String {
    let mut body =
        r#"{"choices":[{"message":{"content":"正常回复","tool_calls":null}}]}"#.to_owned();
    body.push_str(&" ".repeat(size - body.len()));
    body
}

// 用与应用相同的客户端核对重定向策略和 128 KiB 响应边界，不连接外部模型。
#[tokio::test]
async fn model_transport_keeps_response_limit_and_rejects_redirects() {
    use axum::response::Redirect;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/limit", post(|| async { padded_response(128 * 1024) }))
        .route("/over", post(|| async { padded_response(128 * 1024 + 1) }))
        .route(
            "/redirect",
            post(|| async { Redirect::temporary("/limit") }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut state = AgentState {
        db: DatabaseConnection::Disconnected,
        client: deepseek::client().unwrap(),
        api_key: None,
        capacity: Arc::new(Semaphore::new(1)),
        model_endpoint: Some(format!("{origin}/limit")),
    };
    let reply = request_model(&state, "test-key", &[], &[]).await.unwrap();
    assert_eq!(reply.content.as_deref(), Some("正常回复"));
    assert!(reply.tool_calls.is_none());

    for path in ["over", "redirect"] {
        state.model_endpoint = Some(format!("{origin}/{path}"));
        let status = request_model(&state, "test-key", &[], &[]).await.err();
        assert_eq!(status, Some(StatusCode::BAD_GATEWAY), "{path}");
    }
    server.abort();
}

// 用当前用户消息选择持久化动作，并记录上游实际能看到的内容。
async fn search_model(
    State(calls): State<Arc<Mutex<Vec<Value>>>>,
    Json(request): Json<Value>,
) -> Json<Value> {
    let messages = request["messages"].as_array().unwrap();
    let prompt = messages.last().unwrap()["content"].as_str().unwrap().trim();
    let tool = if matches!(prompt, "显示电影片单" | "显示第二批电影片单") {
        "list_content"
    } else {
        "catalog_search"
    };
    let action = match prompt {
        "显示电影片单" => json!({"kind":"movie"}),
        "显示第二批电影片单" => json!({"kind":"movie","page":2,"size":100}),
        "寻找 70 分钟以内的科幻片" => json!({"action":"start","patch":{
            "keyword":"共同词","genres":["测试科幻"],"max_duration_minutes":70,"size":1
        }}),
        "只看 2020 年以后的" => json!({"action":"refine","patch":{"year_min":2021}}),
        "改成 2020 年及以后" => json!({"action":"refine","patch":{"year_min":2020}}),
        "恢复全部" | "验证写入失败" => json!({"action":"start"}),
        "找 100 部" => json!({"action":"start","patch":{"size":100}}),
        "找 100 部完全不匹配的影片" => {
            json!({"action":"start","patch":{"size":100,"keyword":"不存在的片名"}})
        }
        "剧集 60 分钟以内" => {
            json!({"action":"start","patch":{"kind":"series","max_duration_minutes":60}})
        }
        "未知题材" => json!({"action":"refine","patch":{"genres":["未登记题材"]}}),
        "没有可见作品的停用题材" => {
            json!({"action":"refine","patch":{"genres":["停用空题材"]}})
        }
        "可见作品的停用题材" => {
            json!({"action":"start","patch":{"genres":["停用可见题材"]}})
        }
        "同时匹配两种题材" => json!({"action":"start","patch":{
            "kind":"movie","genres":["Orbit","Archive"],"genre_match":"all"
        }}),
        "只添加年份" => json!({"action":"refine","patch":{"year_min":2020}}),
        "替换为另两种题材" => {
            json!({"action":"refine","patch":{"genres":["ORBIT","Archive"]}})
        }
        "精确停用题材" => json!({"action":"start","patch":{"genres":["ORBIT"]}}),
        "折叠唯一题材" => json!({"action":"start","patch":{"genres":["archive"]}}),
        "折叠歧义题材" => json!({"action":"refine","patch":{"genres":["orbit"]}}),
        "冲突年份" => json!({"action":"refine","patch":{"year_min":2022,"year_max":2000}}),
        "恶意 SQL" => json!({"action":"start","patch":{"sql":"SELECT * FROM movie"}}),
        "伪造条目" => {
            json!({"action":"detail","position":1,"id":"00000000-0000-0000-0000-000000000001"})
        }
        "伪造范围" => json!({"action":"start","patch":{"visibility":"all_statuses"}}),
        "超时" => {
            // 拉长替身响应时间，验证模型连接超时不会更新已保存的锚点。
            tokio::time::sleep(Duration::from_secs(2)).await;
            json!({"action":"start"})
        }
        _ => panic!("意外的模型请求：{prompt}"),
    };
    calls.lock().await.push(request);
    Json(json!({"choices":[{"message":{
        "content":null,"tool_calls":[{
            "id":"search_test","function":{"name":tool,"arguments":action.to_string()}
        }]
    }}]}))
}

// 对完整聊天入口发起测试请求；输入轮次沿用浏览器字符串形式。
async fn ask_search(
    state: &AgentState,
    owner: Owner,
    message: &str,
    anchor: Option<&str>,
) -> Result<Value, StatusCode> {
    chat(
        state,
        owner,
        ChatRequest {
            message: message.to_owned(),
            search_turn_id: anchor.map(str::to_owned),
        },
    )
    .await
    .map(|reply| serde_json::to_value(reply.0).unwrap())
}

// 真实目录与替身模型验证近似自然语言输入、补丁、空首批及出站最小数据。
#[tokio::test]
async fn search_actions_merge_conditions_and_keep_data_local() {
    let db = support::TestDatabase::migrated("agent_search_model").await;
    db.execute_unprepared(r#"
INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES
('70000000-0000-0000-0000-000000000001', 'Viewer', 'viewer', 'unused');
INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose)
SELECT hash::uuid, 'video/' || left(hash, 2) || '/' || hash || '.mp4', 'video.mp4', 'video/mp4', 1, 'video'
FROM (SELECT lpad(n::text, 32, 'a') AS hash FROM generate_series(1, 4) n) fixture;
INSERT INTO movie (id, name, synopsis, year, duration_seconds, status, published_at, video_asset_id, is_private) VALUES
('71000000-0000-0000-0000-000000000001', '不可出站私密片一', '共同词和不可出站简介', 2020, 3600, 'published', '2026-02-01', 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaa1', true),
('71000000-0000-0000-0000-000000000002', '不可出站私密片二', '共同词', 2019, 4200, 'published', '2026-01-01', 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaa2', true),
('71000000-0000-0000-0000-000000000003', '更长片名', '共同词', 2022, 6000, 'published', '2026-03-01', 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaa3', false);
INSERT INTO series (id, name, synopsis, year, status, published_at) VALUES
('72000000-0000-0000-0000-000000000001', '片库剧集', '共同词', 2021, 'published', '2026-04-01');
INSERT INTO season (id, series_id, number) VALUES
('72000000-0000-0000-0000-000000000002', '72000000-0000-0000-0000-000000000001', 1);
INSERT INTO episode (id, season_id, number, name, status, published_at, video_asset_id) VALUES
('72000000-0000-0000-0000-000000000003', '72000000-0000-0000-0000-000000000002', 1, '首集', 'published', '2026-04-01', 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaa4');
INSERT INTO genre (id, name, sort_order, enabled) VALUES
('73000000-0000-0000-0000-000000000001', '测试科幻', 0, true),
('73000000-0000-0000-0000-000000000002', '停用空题材', 1, false),
('73000000-0000-0000-0000-000000000003', '停用可见题材', 2, false);
INSERT INTO movie_genre (movie_id, genre_id)
SELECT id, '73000000-0000-0000-0000-000000000001' FROM movie;
INSERT INTO movie_genre (movie_id, genre_id) VALUES
('71000000-0000-0000-0000-000000000001', '73000000-0000-0000-0000-000000000003');
INSERT INTO series_genre (series_id, genre_id) VALUES
('72000000-0000-0000-0000-000000000001', '73000000-0000-0000-0000-000000000001');
INSERT INTO agent_turn (viewer_id, prompt, reply, local_reply) VALUES
('70000000-0000-0000-0000-000000000001', '旧问题含私密片名', '旧助手正文有精确计数', '旧本地回复有私密简介');
"#).await.unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/chat", post(search_model))
        .with_state(calls.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let state = AgentState {
        db: db.connection(),
        client: deepseek::client().unwrap(),
        api_key: Some(Arc::from("test-key")),
        capacity: Arc::new(Semaphore::new(1)),
        model_endpoint: Some(endpoint),
    };
    let owner = Owner::Viewer("70000000-0000-0000-0000-000000000001".parse().unwrap());

    let first = ask_search(&state, owner, "  寻找 70 分钟以内的科幻片 ", None)
        .await
        .unwrap();
    let anchor = first["id"].as_str().unwrap();
    assert_eq!(
        first["search"],
        json!({
            "turn_id": anchor,
            "summary": "电影（按时长筛选） · 全部可见 · 关键词「共同词」 · 题材 测试科幻 · 时长最多 70 分钟 · 最近发布",
            "page": 1, "size": 1, "total": 2, "has_more": true,
            "cards": [{
                "name": "不可出站私密片一", "synopsis": "共同词和不可出站简介", "is_private": true,
                "year": 2020, "duration_seconds": 3600, "poster_url": null,
                "genres": [
                    {"id":"73000000-0000-0000-0000-000000000001","name":"测试科幻"},
                    {"id":"73000000-0000-0000-0000-000000000003","name":"停用可见题材"}
                ],
                "playback": {"kind":"movie","movie_id":"71000000-0000-0000-0000-000000000001"}
            }]
        })
    );

    let empty = ask_search(&state, owner, "只看 2020 年以后的", Some(anchor))
        .await
        .unwrap();
    assert_eq!(empty["search"]["total"], 0);
    assert_eq!(empty["search"]["cards"], json!([]));
    let restored = ask_search(&state, owner, "改成 2020 年及以后", empty["id"].as_str())
        .await
        .unwrap();
    assert_eq!(restored["search"]["total"], 1);
    for condition in ["共同词", "测试科幻", "2020", "70"] {
        assert!(
            restored["search"]["summary"]
                .as_str()
                .unwrap()
                .contains(condition)
        );
    }

    let state_without_model = AgentState {
        api_key: None,
        ..state.clone()
    };
    let expanded = ask_search(
        &state_without_model,
        owner,
        "时长不限",
        restored["id"].as_str(),
    )
    .await
    .unwrap();
    assert_eq!(expanded["search"]["total"], 3);
    assert_eq!(expanded["search"]["size"], 1);
    assert_eq!(expanded["search"]["cards"][0]["playback"]["kind"], "series");
    assert_eq!(
        expanded["search"]["cards"][0]["playback"]["episode_id"],
        "72000000-0000-0000-0000-000000000003"
    );

    let local_next = ask_search(&state_without_model, owner, "看下一页", Some(anchor))
        .await
        .unwrap();
    assert_eq!(local_next["search"]["page"], 2);
    assert_eq!(local_next["search"]["cards"][0]["name"], "不可出站私密片二");
    let details = ask_search(&state_without_model, owner, "第一部讲什么？", Some(anchor))
        .await
        .unwrap();
    assert!(details["reply"].as_str().unwrap().contains("不可出站简介"));
    assert!(details.get("search").is_none());
    let outside = ask_search(
        &state_without_model,
        owner,
        "请介绍一下第十一部",
        Some(anchor),
    )
    .await
    .unwrap();
    assert_eq!(outside["reply"], "当前批有 1 项，请提供有效序号。");
    assert!(outside.get("search").is_none());
    let final_page = ask_search(
        &state_without_model,
        owner,
        "下一批",
        local_next["id"].as_str(),
    )
    .await
    .unwrap();
    assert_eq!(final_page["reply"], "已到最后一批。");
    assert!(final_page.get("search").is_none());

    let independent = ask_search(&state, owner, "恢复全部", Some(anchor))
        .await
        .unwrap();
    assert_eq!(independent["search"]["total"], 4);
    assert_eq!(independent["search"]["size"], 5);
    let capped = ask_search(&state, owner, "找 100 部", Some(anchor))
        .await
        .unwrap();
    assert_eq!(capped["search"]["size"], 10);
    assert!(capped["reply"].as_str().unwrap().contains("最多"));
    let disabled = ask_search(&state, owner, "可见作品的停用题材", Some(anchor))
        .await
        .unwrap();
    assert_eq!(disabled["search"]["total"], 1);

    for prompt in [
        "剧集 60 分钟以内",
        "未知题材",
        "没有可见作品的停用题材",
        "冲突年份",
        "恶意 SQL",
        "伪造条目",
        "伪造范围",
    ] {
        let clarification = ask_search(&state, owner, prompt, Some(anchor))
            .await
            .unwrap();
        assert!(
            clarification.get("search").is_none(),
            "{prompt}: {clarification}"
        );
        assert!(
            clarification.get("search_notice").is_none(),
            "{prompt}: {clarification}"
        );
        let turn_id = clarification["id"].as_str().unwrap();
        assert!(
            search_history::load_anchor(&state.db, owner, Some(turn_id))
                .await
                .unwrap()
                .is_none()
        );
    }
    let timeout = AgentState {
        client: reqwest::Client::builder()
            .timeout(Duration::from_millis(50))
            .build()
            .unwrap(),
        ..state.clone()
    };
    assert_eq!(
        ask_search(&timeout, owner, "超时", Some(anchor)).await,
        Err(StatusCode::GATEWAY_TIMEOUT)
    );
    assert!(
        search_history::load_anchor(&timeout.db, owner, Some(anchor))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        ask_search(&state_without_model, owner, "找历史剧", Some(anchor)).await,
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );

    // 实际查询成功但保存失败时不发放锚点，也不能改变首屏最新搜索。
    db.execute_unprepared("ALTER TABLE agent_turn ADD CHECK (prompt <> '验证写入失败')")
        .await
        .unwrap();
    assert_eq!(
        ask_search(&state, owner, "验证写入失败", Some(anchor)).await,
        Err(StatusCode::INTERNAL_SERVER_ERROR)
    );
    let (latest, _) = search_history::load_anchor(&timeout.db, owner, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.to_string(), disabled["id"]);

    // 上一批曾是末批，但片库变化后，用户主动请求下一批仍按当前数据查询。
    assert_eq!(restored["search"]["has_more"], false);
    db.execute_unprepared("UPDATE movie SET year = 2020 WHERE name = '不可出站私密片二'")
        .await
        .unwrap();
    let new_next = ask_search(
        &state_without_model,
        owner,
        "下一批",
        restored["id"].as_str(),
    )
    .await
    .unwrap();
    assert_eq!(new_next["search"]["page"], 2);
    assert_eq!(new_next["search"]["total"], 2);
    assert_eq!(new_next["search"]["cards"][0]["name"], "不可出站私密片二");

    let capped_empty = ask_search(&state, owner, "找 100 部完全不匹配的影片", Some(anchor))
        .await
        .unwrap();
    assert_eq!(capped_empty["search"]["total"], 0);
    assert_eq!(capped_empty["search"]["size"], 10);
    assert!(
        capped_empty["reply"]
            .as_str()
            .unwrap()
            .contains("没有符合条件")
    );
    assert!(
        capped_empty["reply"]
            .as_str()
            .unwrap()
            .contains("每批最多显示 10 部")
    );

    // 既有锚点只含两部短片；各类片单都应生成自己的首批并用自己的规模翻页。
    db.execute_unprepared(r#"
INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose)
SELECT hash::uuid, 'video/' || left(hash, 2) || '/' || hash || '.mp4', 'video.mp4', 'video/mp4', 1, 'video'
FROM (SELECT lpad(lpad(n::text, 2, '0'), 32, 'd') AS hash FROM generate_series(1, 22) n) assets;
INSERT INTO movie (id, name, is_private, status, published_at, video_asset_id)
SELECT gen_random_uuid(), '合成电影' || n, n <> 22, 'published', '2027-01-01'::date + n,
       lpad(lpad(n::text, 2, '0'), 32, 'd')::uuid
FROM generate_series(1, 22) n;
"#).await.unwrap();

    let private_catalog = ask_search(&state_without_model, owner, "私密电影列表", Some(anchor))
        .await
        .unwrap();
    let general_catalog = ask_search(&state, owner, "显示电影片单", Some(anchor))
        .await
        .unwrap();

    for (first, total, top, next_top) in [
        (private_catalog, 23, "合成电影21", "合成电影16"),
        (general_catalog, 25, "合成电影22", "合成电影17"),
    ] {
        assert_eq!(first["search"]["turn_id"], first["id"]);
        assert_ne!(first["search"]["turn_id"], anchor);
        assert_eq!(first["search"]["total"], total);
        assert_eq!(first["search"]["page"], 1);
        assert_eq!(first["search"]["size"], 5);
        assert_eq!(first["search"]["has_more"], true);
        assert_eq!(first["search"]["cards"][0]["name"], top);
        assert_eq!(first["search"]["cards"].as_array().unwrap().len(), 5);
        let next = ask_search(
            &state_without_model,
            owner,
            "下一页",
            first["search"]["turn_id"].as_str(),
        )
        .await
        .unwrap();
        assert_eq!(next["search"]["page"], 2);
        assert_eq!(next["search"]["total"], total);
        assert_eq!(next["search"]["cards"][0]["name"], next_top);
    }

    let page = ask_search(&state, owner, "显示第二批电影片单", Some(anchor))
        .await
        .unwrap();
    assert_eq!(page["search"]["turn_id"], page["id"]);
    assert_eq!(page["search"]["page"], 2);
    assert_eq!(page["search"]["size"], 10);
    assert_eq!(page["search"]["total"], 25);
    assert_eq!(page["search"]["cards"][0]["name"], "合成电影12");
    assert!(
        page["reply"]
            .as_str()
            .unwrap()
            .contains("每批最多显示 10 部")
    );

    // 同名的大小写变体各自关联可见影片；停用且未被引用的变体不能造成歧义。
    db.execute_unprepared(
        r#"
INSERT INTO genre (id, name, sort_order, enabled) VALUES
('73000000-0000-0000-0000-000000000004', 'Orbit', 3, true),
('73000000-0000-0000-0000-000000000005', 'ORBIT', 4, false),
('73000000-0000-0000-0000-000000000006', 'Archive', 5, true),
('73000000-0000-0000-0000-000000000007', 'ARCHIVE', 6, false);
INSERT INTO movie_genre (movie_id, genre_id) VALUES
('71000000-0000-0000-0000-000000000001', '73000000-0000-0000-0000-000000000004'),
('71000000-0000-0000-0000-000000000002', '73000000-0000-0000-0000-000000000005'),
('71000000-0000-0000-0000-000000000001', '73000000-0000-0000-0000-000000000006'),
('71000000-0000-0000-0000-000000000003', '73000000-0000-0000-0000-000000000006');
"#,
    )
    .await
    .unwrap();
    let both = ask_search(&state, owner, "同时匹配两种题材", None)
        .await
        .unwrap();
    assert_eq!(both["search"]["total"], 1);
    let with_year = ask_search(&state, owner, "只添加年份", both["id"].as_str())
        .await
        .unwrap();
    assert_eq!(with_year["search"]["total"], 1);
    assert!(
        with_year["search"]["summary"]
            .as_str()
            .unwrap()
            .contains("Orbit 和 Archive")
    );
    let replaced = ask_search(&state, owner, "替换为另两种题材", with_year["id"].as_str())
        .await
        .unwrap();
    let exact = ask_search(&state, owner, "精确停用题材", None)
        .await
        .unwrap();
    let unique = ask_search(&state, owner, "折叠唯一题材", None)
        .await
        .unwrap();
    let ambiguous = ask_search(&state, owner, "折叠歧义题材", replaced["id"].as_str())
        .await
        .unwrap();
    assert_eq!(
        json!({
            "replacement_total": replaced["search"]["total"],
            "exact_title": exact["search"]["cards"][0]["name"],
            "unique_total": unique["search"]["total"],
            "ambiguous_search": ambiguous["search"],
        }),
        json!({
            "replacement_total": 3,
            "exact_title": "不可出站私密片二",
            "unique_total": 2,
            "ambiguous_search": null,
        })
    );
    assert!(ambiguous["reply"].as_str().unwrap().contains("多个"));
    assert!(ambiguous.get("search_notice").is_none());

    let calls = calls.lock().await;
    assert_eq!(calls.len(), 23);
    assert_eq!(
        calls[0]["messages"][1]["content"],
        "  寻找 70 分钟以内的科幻片 "
    );
    let context = calls[1]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .split_once('：')
        .unwrap()
        .1;
    assert_eq!(
        serde_json::from_str::<Value>(context).unwrap(),
        json!({
            "kind":"all", "year_min":null, "year_max":null, "min_duration_minutes":null,
            "max_duration_minutes":70, "size":1
        })
    );
    for request in calls.iter() {
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(
            messages
                .iter()
                .filter(|message| message["role"] == "user")
                .count(),
            1
        );
        assert!(
            messages
                .iter()
                .all(|message| message["role"] == "user" || message["role"] == "system")
        );
        let payload = serde_json::to_string(messages).unwrap();
        for secret in [
            "不可出站私密片一",
            "不可出站私密片二",
            "不可出站简介",
            "共同词",
            "测试科幻",
            "旧问题含私密片名",
            "旧助手正文有精确计数",
            "旧本地回复有私密简介",
            "71000000-0000-0000-0000-000000000001",
            "total",
        ] {
            assert!(!payload.contains(secret), "请求泄漏 {secret}");
        }
    }
    server.abort();
}
