use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
    response::Response,
};
use http_body_util::BodyExt;
use movie_harbor_api::{
    app,
    config::Config,
    entities::{episode, genre, media_asset, season, series, series_genre},
    media::{LocalMediaStorage, StorageEvent, StorageHooks},
    series::service as series_service,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseBackend,
    DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter, Set, Statement, TransactionTrait,
};
use sea_orm_migration::MigratorTrait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;

/// 为测试持有临时媒体目录，并在测试结束时清理。
struct TempRoot(PathBuf);

impl TempRoot {
    /// 在测试准备阶段创建临时目录。
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("movie_harbor_series_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
}

impl AsRef<Path> for TempRoot {
    /// 在测试配置和文件操作时提供临时目录路径。
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    /// 在测试结束时清理测试创建的临时目录。
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 在测试准备阶段构造指向临时目录的应用配置。
fn config(root: &Path) -> Config {
    Config {
        listen_addr: "127.0.0.1:3000".parse().unwrap(),
        database_url: String::new(),
        media_dir: root.into(),
        cookie_secure: true,
        public_origin: "https://harbor.test".into(),
        allow_insecure_lan_http: false,
        trust_proxy_headers: false,
        trusted_proxy_secret: None,
        mcp_api_key_digest: None,
        max_upload_bytes: 4096,
        allowed_video_mime_types: vec!["video/mp4".into(), "video/webm".into()],
        admin_name: Some("Admin".into()),
        admin_initial_password: Some("initial-password".into()),
    }
}

/// 在测试准备阶段创建已迁移的隔离数据库连接。
async fn database() -> DatabaseConnection {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL is required");
    let admin = Database::connect(&url).await.unwrap();
    // 每个测试使用独立 schema 和 search_path，避免并行测试共享表和数据。
    let schema = format!("series_test_{}", Uuid::new_v4().simple());
    admin
        .execute_unprepared(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let mut options = ConnectOptions::new(url);
    options.set_schema_search_path(schema);
    let db = Database::connect(options).await.unwrap();
    migration::Migrator::up(&db, None).await.unwrap();
    db
}

/// 在测试准备或断言阶段执行预期成功的 SQL。
async fn sql(db: &DatabaseConnection, statement: &str) {
    db.execute_unprepared(statement).await.unwrap();
}

/// 在测试中按指定参数构造并发送路由请求。
async fn request(
    app: &Router,
    method: &str,
    path: &str,
    payload: Value,
    cookie: Option<&str>,
    csrf: Option<&str>,
    origin: Option<&str>,
) -> Response {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "harbor.test")
        .header("content-type", "application/json");
    if let Some(value) = cookie {
        builder = builder.header("cookie", value);
    }
    if let Some(value) = csrf {
        builder = builder.header("x-csrf-token", value);
    }
    if let Some(value) = origin {
        builder = builder.header("origin", value);
    }
    let mut request = builder.body(Body::from(payload.to_string())).unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
    ));
    app.clone().oneshot(request).await.unwrap()
}

/// 在断言响应内容时读取并解析 JSON 响应体。
async fn body(response: Response) -> Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

/// 在异常响应断言中检查服务端错误且不泄露存储键。
async fn assert_internal_server_error(response: Response, leaked_storage_key: &str) {
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let raw = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&raw).unwrap(),
        json!({
            "error": "internal server error"
        })
    );
    assert!(!raw.contains(leaked_storage_key));
}

/// 在剧集管理写请求测试前登录预置管理员，并读取 Cookie 与 CSRF 令牌。
async fn credentials(app: &Router) -> (String, String) {
    let response = request(
        app,
        "POST",
        "/api/admin/login",
        json!({"name":"Admin","password":"initial-password"}),
        None,
        None,
        Some("https://harbor.test"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let session = request(
        app,
        "GET",
        "/api/admin/session",
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    let csrf = body(session).await["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    (cookie, csrf)
}

/// 在内容管理测试中携带认证和 CSRF 凭据发送写入请求。
async fn write(
    app: &Router,
    method: &str,
    path: &str,
    payload: Value,
    cookie: &str,
    csrf: &str,
) -> Response {
    request(
        app,
        method,
        path,
        payload,
        Some(cookie),
        Some(csrf),
        Some("https://harbor.test"),
    )
    .await
}

/// 在剧集测试准备阶段通过管理接口创建草稿。
async fn create_series(app: &Router, cookie: &str, csrf: &str, name: &str) -> Value {
    let response = write(
        app,
        "POST",
        "/api/admin/series",
        json!({"name":name,"is_private":false}),
        cookie,
        csrf,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    body(response).await
}

/// 在剧集测试准备阶段通过管理接口新增季。
async fn add_season(
    app: &Router,
    cookie: &str,
    csrf: &str,
    series_id: &str,
    version: i64,
    number: i32,
) -> Response {
    write(
        app,
        "POST",
        &format!("/api/admin/series/{series_id}/seasons"),
        json!({"version":version,"number":number}),
        cookie,
        csrf,
    )
    .await
}

/// 在剧集测试准备阶段通过管理接口新增单集。
async fn add_episode(
    app: &Router,
    cookie: &str,
    csrf: &str,
    hierarchy: (&str, &str),
    series_version: i64,
    number: i32,
    name: &str,
) -> Response {
    let (series_id, season_id) = hierarchy;
    write(
        app,
        "POST",
        &format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes"),
        json!({"version":series_version,"number":number,"name":name}),
        cookie,
        csrf,
    )
    .await
}

/// 在测试准备阶段创建媒体记录和对应物理文件。
async fn create_asset(
    db: &DatabaseConnection,
    root: &Path,
    purpose: &str,
    mime_type: &str,
) -> media_asset::Model {
    const CONTENT: &[u8] = b"registered media";
    let id = Uuid::new_v4();
    let simple = id.simple().to_string();
    let extension = match mime_type {
        "image/png" => "png",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        _ => "bin",
    };
    let key = format!("{purpose}/{}/{}.{}", &simple[..2], simple, extension);
    let path = root.join(&key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, CONTENT).unwrap();
    media_asset::ActiveModel {
        id: Set(id),
        storage_key: Set(key),
        original_name: Set(format!("asset.{extension}")),
        mime_type: Set(mime_type.into()),
        byte_size: Set(16),
        purpose: Set(purpose.into()),
        checksum_sha256: Set(Some(format!("{:x}", Sha256::digest(CONTENT)))),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// 在剧集测试准备阶段关联海报资产。
async fn attach_series_poster(db: &DatabaseConnection, id: Uuid, asset_id: Uuid) {
    let mut active: series::ActiveModel = series::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
        .into();
    active.poster_asset_id = Set(Some(asset_id));
    active.update(db).await.unwrap();
}

/// 在单集测试准备阶段关联视频资产。
async fn attach_episode_video(db: &DatabaseConnection, id: Uuid, asset_id: Uuid) {
    let mut active: episode::ActiveModel = episode::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
        .into();
    active.video_asset_id = Set(Some(asset_id));
    active.update(db).await.unwrap();
}

/// 在删除测试中注入第二次暂存失败，以验证先前文件恢复。
struct FailSecondStage {
    stages: AtomicUsize,
}

impl StorageHooks for FailSecondStage {
    /// 在第二次媒体暂存前注入权限错误，以检验先前文件恢复。
    fn on_event(&self, event: &StorageEvent) -> io::Result<()> {
        if matches!(event, StorageEvent::BeforeStage(_))
            && self.stages.fetch_add(1, Ordering::SeqCst) == 1
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected stage permission failure",
            ));
        }
        Ok(())
    }
}

#[cfg(unix)]
/// 在暂存后将操作目录设为只读，以触发清理收尾失败。
struct MakeOperationReadOnlyAfterStage {
    root: PathBuf,
}

#[cfg(unix)]
impl StorageHooks for MakeOperationReadOnlyAfterStage {
    /// 在暂存重命名后将操作目录设为只读，触发删除收尾失败。
    fn on_event(&self, event: &StorageEvent) -> io::Result<()> {
        if matches!(event, StorageEvent::AfterStageRename(_)) {
            let operation = std::fs::read_dir(self.root.join(".operations"))?
                .next()
                .expect("the removal operation exists")?
                .path();
            std::fs::set_permissions(operation, std::fs::Permissions::from_mode(0o500))?;
        }
        Ok(())
    }
}

/// 在层级测试中从响应提取季和单集标识。
async fn hierarchy_ids(value: &Value) -> (String, String) {
    (
        value["seasons"][0]["id"].as_str().unwrap().to_owned(),
        value["seasons"][0]["episodes"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}

// Catches missing route registration, auth/CSRF/origin bypass, DTO leakage, and missing versions.
#[tokio::test]
/// 验证剧集管理接口创建和列出带版本的层级且不泄露存储键。
async fn admin_routes_create_list_and_return_versioned_hierarchy_without_storage_keys() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();

    assert_eq!(
        request(
            &app,
            "POST",
            "/api/admin/series",
            json!({"name":"The Expanse","is_private":false}),
            None,
            None,
            Some("https://harbor.test"),
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let (cookie, csrf) = credentials(&app).await;
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/admin/series",
            json!({"name":"The Expanse","is_private":false}),
            Some(&cookie),
            None,
            Some("https://harbor.test"),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &app,
            "POST",
            "/api/admin/series",
            json!({"name":"The Expanse","is_private":false}),
            Some(&cookie),
            Some(&csrf),
            Some("https://evil.test"),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    let created = create_series(&app, &cookie, &csrf, "  The Expanse  ").await;
    assert_eq!(created["name"], "The Expanse");
    assert_eq!(created["status"], "draft");
    assert_eq!(created["version"], 1);
    assert_eq!(created["genres"], json!([]));
    assert_eq!(created["seasons"], json!([]));
    assert!(created.get("storage_key").is_none());
    let id = created["id"].as_str().unwrap();

    let season_response = add_season(&app, &cookie, &csrf, id, 1, 1).await;
    assert_eq!(season_response.status(), StatusCode::CREATED);
    let with_season = body(season_response).await;
    assert_eq!(with_season["version"], 2);
    assert_eq!(with_season["seasons"][0]["number"], 1);
    let season_object = with_season["seasons"][0].as_object().unwrap();
    assert_eq!(season_object.len(), 3);
    assert!(season_object.contains_key("id"));
    assert!(season_object.contains_key("number"));
    assert!(season_object.contains_key("episodes"));
    let season_id = with_season["seasons"][0]["id"].as_str().unwrap();

    let episode_response =
        add_episode(&app, &cookie, &csrf, (id, season_id), 2, 1, "  Dulcinea  ").await;
    assert_eq!(episode_response.status(), StatusCode::CREATED);
    let hierarchy = body(episode_response).await;
    assert_eq!(hierarchy["version"], 3);
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap();
    let updated = write(
        &app,
        "PATCH",
        &format!("/api/admin/series/{id}/seasons/{season_id}/episodes/{episode_id}"),
        json!({"version": 1, "number": 1, "name": "Dulcinea", "duration_seconds": 2700}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let hierarchy = body(
        request(
            &app,
            "GET",
            &format!("/api/admin/series/{id}"),
            json!(null),
            Some(&cookie),
            None,
            None,
        )
        .await,
    )
    .await;
    let episode = &hierarchy["seasons"][0]["episodes"][0];
    assert!(episode.get("synopsis").is_none());
    assert_eq!(episode["name"], "Dulcinea");
    assert_eq!(episode["duration_seconds"], 2700);
    assert_eq!(episode["version"], 2);
    assert!(
        hierarchy["seasons"][0]["episodes"][0]
            .get("storage_key")
            .is_none()
    );

    let detail = request(
        &app,
        "GET",
        &format!("/api/admin/series/{id}"),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(detail.status(), StatusCode::OK);
    assert_eq!(body(detail).await, hierarchy);
    let listed = request(
        &app,
        "GET",
        "/api/admin/series?status=draft&name=xpan",
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(listed.status(), StatusCode::OK);
    assert_eq!(body(listed).await, json!([hierarchy]));
}

// Catches a missing managed-media path on nested episode responses.
#[tokio::test]
/// 验证剧集管理详情包含受控的单集视频本地路径。
async fn series_admin_detail_includes_a_controlled_episode_video_local_path() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Path series").await;
    let series_id = created["id"].as_str().unwrap();
    let with_season = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = with_season["seasons"][0]["id"].as_str().unwrap();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (series_id, season_id),
            2,
            1,
            "Path episode",
        )
        .await,
    )
    .await;
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap();
    sql(
        &db,
        &format!(
            "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('cd000000-0000-0000-0000-000000000002', 'video/cd/cd000000000000000000000000000002.mp4', 'path.mp4', 'video/mp4', 1, 'video'); UPDATE episode SET video_asset_id='cd000000-0000-0000-0000-000000000002' WHERE id='{episode_id}'"
        ),
    )
    .await;

    let response = request(
        &app,
        "GET",
        &format!("/api/admin/series/{series_id}"),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let payload = body(response).await;
    let episode = &payload["seasons"][0]["episodes"][0];
    assert_eq!(
        episode["video"]["local_path"],
        "/media/video/cd/cd000000000000000000000000000002.mp4"
    );
}

#[tokio::test]
/// 验证剧集详情拒绝畸形单集视频存储键且不泄露其内容。
async fn series_admin_detail_rejects_a_malformed_episode_video_storage_key_without_leaking_it() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Malformed path series").await;
    let series_id = created["id"].as_str().unwrap();
    let with_season = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = with_season["seasons"][0]["id"].as_str().unwrap();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (series_id, season_id),
            2,
            1,
            "Malformed path episode",
        )
        .await,
    )
    .await;
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap();
    let leaked_storage_key = "video/cd/../outside.mp4";
    sql(
        &db,
        &format!(
            "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('cd000000-0000-0000-0000-000000000011', '{leaked_storage_key}', 'outside.mp4', 'video/mp4', 1, 'video'); UPDATE episode SET video_asset_id='cd000000-0000-0000-0000-000000000011' WHERE id='{episode_id}'"
        ),
    )
    .await;

    let response = request(
        &app,
        "GET",
        &format!("/api/admin/series/{series_id}"),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_internal_server_error(response, leaked_storage_key).await;
}

#[tokio::test]
/// 验证剧集详情拒绝用途错误的单集视频且不泄露存储键。
async fn series_admin_detail_rejects_an_episode_video_asset_with_the_wrong_purpose_without_leaking_it()
 {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Wrong purpose series").await;
    let series_id = created["id"].as_str().unwrap();
    let with_season = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = with_season["seasons"][0]["id"].as_str().unwrap();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (series_id, season_id),
            2,
            1,
            "Wrong purpose episode",
        )
        .await,
    )
    .await;
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap();
    let leaked_storage_key = "poster/cd/cd000000000000000000000000000011.png";
    sql(
        &db,
        &format!(
            "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('cd000000-0000-0000-0000-000000000012', '{leaked_storage_key}', 'poster.png', 'image/png', 1, 'poster'); UPDATE episode SET video_asset_id='cd000000-0000-0000-0000-000000000012' WHERE id='{episode_id}'"
        ),
    )
    .await;

    let response = request(
        &app,
        "GET",
        &format!("/api/admin/series/{series_id}"),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_internal_server_error(response, leaked_storage_key).await;
}

// Catches partial metadata/genre commits and accidental removal/addition of inactive genres.
#[tokio::test]
/// 验证剧集草稿更新原子执行并保留已有停用题材。
async fn draft_series_updates_are_atomic_and_preserve_inactive_existing_genres() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let genres = genre::Entity::find().all(&db).await.unwrap();
    let existing_id = genres[0].id;
    let inactive_new_id = genres[1].id;
    let replacement_id = genres[2].id;
    let created = create_series(&app, &cookie, &csrf, "Draft").await;
    let id = created["id"].as_str().unwrap();

    let updated = write(
        &app,
        "PATCH",
        &format!("/api/admin/series/{id}"),
        json!({
            "version":1,
            "name":"Updated",
            "synopsis":"Belter politics",
            "year":2015,
            "genre_ids":[existing_id.to_string()]
        }),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);
    assert_eq!(body(updated).await["version"], 2);

    for genre_id in [existing_id, inactive_new_id] {
        let mut active: genre::ActiveModel = genre::Entity::find_by_id(genre_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .into();
        active.enabled = Set(false);
        active.update(&db).await.unwrap();
    }
    let rejected = write(
        &app,
        "PATCH",
        &format!("/api/admin/series/{id}"),
        json!({"version":2,"name":"Must roll back","genre_ids":[inactive_new_id.to_string()]}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let current = series::Entity::find_by_id(id.parse::<Uuid>().unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.name, "Updated");
    assert_eq!(current.version, 2);

    let changed = write(
        &app,
        "PATCH",
        &format!("/api/admin/series/{id}"),
        json!({"version":2,"genre_ids":[replacement_id.to_string()]}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(changed.status(), StatusCode::OK);
    let changed = body(changed).await;
    let ids = changed["genres"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(ids.contains(&existing_id.to_string().as_str()));
    assert!(ids.contains(&replacement_id.to_string().as_str()));
    assert_eq!(
        series_genre::Entity::find()
            .filter(series_genre::Column::SeriesId.eq(id.parse::<Uuid>().unwrap()))
            .count(&db)
            .await
            .unwrap(),
        2
    );
}

// Catches unscoped IDs, absent optimistic predicates, and non-deterministic unique violations.
#[tokio::test]
/// 验证层级操作限制标识所属范围并串行处理重复序号。
async fn hierarchy_commands_scope_ids_and_serialize_duplicate_numbers() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let first = create_series(&app, &cookie, &csrf, "First").await;
    let second = create_series(&app, &cookie, &csrf, "Second").await;
    let first_id = first["id"].as_str().unwrap();
    let second_id = second["id"].as_str().unwrap();

    let season = add_season(&app, &cookie, &csrf, first_id, 1, 1).await;
    assert_eq!(season.status(), StatusCode::CREATED);
    let first_hierarchy = body(season).await;
    let first_season_id = first_hierarchy["seasons"][0]["id"].as_str().unwrap();
    assert_eq!(
        add_season(&app, &cookie, &csrf, first_id, 1, 2)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        add_season(&app, &cookie, &csrf, first_id, 2, 1)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        add_season(&app, &cookie, &csrf, second_id, 1, 1)
            .await
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (second_id, first_season_id),
            2,
            1,
            "Wrong parent"
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (first_id, first_season_id),
            2,
            1,
            "   "
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    let episode = add_episode(
        &app,
        &cookie,
        &csrf,
        (first_id, first_season_id),
        2,
        1,
        "Pilot",
    )
    .await;
    assert_eq!(episode.status(), StatusCode::CREATED);
    assert_eq!(body(episode).await["version"], 3);
    assert_eq!(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (first_id, first_season_id),
            3,
            1,
            "Duplicate"
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        series::Entity::find_by_id(first_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        3
    );

    let concurrent = create_series(&app, &cookie, &csrf, "Concurrent seasons").await;
    let concurrent_id = concurrent["id"].as_str().unwrap().to_owned();
    let one = add_season(&app, &cookie, &csrf, &concurrent_id, 1, 1);
    let two = add_season(&app, &cookie, &csrf, &concurrent_id, 1, 1);
    let (one, two) = tokio::join!(one, two);
    let mut statuses = [one.status(), two.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    assert_eq!(
        season::Entity::find()
            .filter(season::Column::SeriesId.eq(concurrent_id.parse::<Uuid>().unwrap()))
            .count(&db)
            .await
            .unwrap(),
        1
    );
}

/// 验证自定义季名的创建、旧请求保留、并发校验和清空。
#[tokio::test]
async fn season_display_name_can_be_set_preserved_and_cleared() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db, &config(root.as_ref())).await.unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let series = create_series(&app, &cookie, &csrf, "Season labels").await;
    let id = series["id"].as_str().unwrap();
    let url = format!("/api/admin/series/{id}/seasons");
    let created = write(
        &app,
        "POST",
        &url,
        json!({"version":1,"number":2,"name":" 彩蛋 "}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = body(created).await;
    assert_eq!(created["seasons"][0]["name"], "彩蛋");
    let season_id = created["seasons"][0]["id"].as_str().unwrap();
    let url = format!("{url}/{season_id}");
    let renamed_number = write(
        &app,
        "PATCH",
        &url,
        json!({"version":2,"number":3}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(renamed_number.status(), StatusCode::OK);
    let renamed_number = body(renamed_number).await;
    assert_eq!(renamed_number["seasons"][0]["number"], 3);
    assert_eq!(renamed_number["seasons"][0]["name"], "彩蛋");
    let stale = write(
        &app,
        "PATCH",
        &url,
        json!({"version":2,"number":3,"name":"花絮"}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let cleared = write(
        &app,
        "PATCH",
        &url,
        json!({"version":3,"number":3,"name":null}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(cleared.status(), StatusCode::OK);
    let cleared = body(cleared).await;
    assert_eq!(cleared["seasons"][0]["name"], Value::Null);
    assert_eq!(cleared["version"], 4);
}

// Catches treating a published series as fully frozen or failing to protect published seasons.
#[tokio::test]
/// 验证已发布剧集自身只读但可新增草稿子项。
async fn published_series_is_read_only_but_accepts_new_draft_children() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Ongoing").await;
    let series_id = created["id"].as_str().unwrap().to_owned();
    let hierarchy = body(add_season(&app, &cookie, &csrf, &series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap().to_owned();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (&series_id, &season_id),
            2,
            1,
            "Pilot",
        )
        .await,
    )
    .await;
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let poster = create_asset(&db, root.as_ref(), "poster", "image/png").await;
    let video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_series_poster(&db, series_id.parse().unwrap(), poster.id).await;
    attach_episode_video(&db, episode_id.parse().unwrap(), video.id).await;

    let episode_published = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/publish"),
        json!({"version":1}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(episode_published.status(), StatusCode::OK);
    let episode_published = body(episode_published).await;
    assert_eq!(episode_published["series_version"], 4);
    assert_eq!(episode_published["episode"]["version"], 2);

    let published = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/publish"),
        json!({"version":4}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(published.status(), StatusCode::OK);
    assert_eq!(body(published).await["version"], 5);
    assert_eq!(
        write(
            &app,
            "PATCH",
            &format!("/api/admin/series/{series_id}"),
            json!({"version":5,"name":"Forbidden"}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );

    let added = add_season(&app, &cookie, &csrf, &series_id, 5, 2).await;
    assert_eq!(added.status(), StatusCode::CREATED);
    let added = body(added).await;
    let second_season_id = added["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["number"] == 2)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let added_episode = add_episode(
        &app,
        &cookie,
        &csrf,
        (&series_id, &second_season_id),
        6,
        1,
        "New draft",
    )
    .await;
    assert_eq!(added_episode.status(), StatusCode::CREATED);
    assert_eq!(body(added_episode).await["version"], 7);

    for (method, path, payload) in [
        (
            "PATCH",
            format!("/api/admin/series/{series_id}/seasons/{season_id}"),
            json!({"version":7,"number":3}),
        ),
        (
            "DELETE",
            format!("/api/admin/series/{series_id}/seasons/{season_id}"),
            json!({"version":7}),
        ),
    ] {
        assert_eq!(
            write(&app, method, &path, payload, &cookie, &csrf)
                .await
                .status(),
            StatusCode::CONFLICT
        );
    }
    let renumbered = write(
        &app,
        "PATCH",
        &format!("/api/admin/series/{series_id}/seasons/{second_season_id}"),
        json!({"version":7,"number":4}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(renumbered.status(), StatusCode::OK);
    assert_eq!(body(renumbered).await["version"], 8);
    let deleted_draft_season = write(
        &app,
        "DELETE",
        &format!("/api/admin/series/{series_id}/seasons/{second_season_id}"),
        json!({"version":8}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(deleted_draft_season.status(), StatusCode::OK);
    let deleted_draft_season = body(deleted_draft_season).await;
    assert_eq!(deleted_draft_season, json!({"deleted_media_count":0}));
    let current = request(
        &app,
        "GET",
        &format!("/api/admin/series/{series_id}"),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    let current = body(current).await;
    assert_eq!(current["version"], 9);
    assert_eq!(current["seasons"].as_array().unwrap().len(), 1);
}

// Catches missing publish requirements, invalid transitions, and non-idempotent retries.
#[tokio::test]
/// 验证组合生命周期检查媒体并在父剧归档时保留子项状态。
async fn combined_lifecycle_validates_media_and_preserves_child_state_when_parent_is_archived() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Lifecycle").await;
    let series_id = created["id"].as_str().unwrap().to_owned();
    let hierarchy = body(add_season(&app, &cookie, &csrf, &series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap().to_owned();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (&series_id, &season_id),
            2,
            1,
            "Pilot",
        )
        .await,
    )
    .await;
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let no_published_episode = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/publish"),
        json!({"version":3}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(
        no_published_episode.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        body(no_published_episode).await["fields"],
        json!(["episodes"])
    );

    let missing_episode_media = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/publish"),
        json!({"version":1}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(
        missing_episode_media.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        body(missing_episode_media).await["fields"],
        json!(["video"])
    );
    let video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_episode_video(&db, episode_id.parse().unwrap(), video.id).await;
    let episode_published = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/publish"),
        json!({"version":1}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(episode_published.status(), StatusCode::OK);
    let episode_published = body(episode_published).await;
    assert_eq!(episode_published["episode"]["status"], "published");
    assert_eq!(episode_published["series_version"], 4);
    let repeated_episode = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/publish"),
        json!({"version":1}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(repeated_episode.status(), StatusCode::OK);
    assert_eq!(body(repeated_episode).await["series_version"], 4);

    let published_without_poster = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/publish"),
        json!({"version":4}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(published_without_poster.status(), StatusCode::OK);
    let archived = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/archive"),
        json!({"version":5}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    let archived = body(archived).await;
    assert_eq!(archived["status"], "archived");
    assert_eq!(archived["version"], 6);
    assert_eq!(archived["seasons"][0]["episodes"][0]["status"], "published");
    let repeated_archive = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/archive"),
        json!({"version":5}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(repeated_archive.status(), StatusCode::OK);
    assert_eq!(body(repeated_archive).await["version"], 6);

    let effective_count = db
        .query_one(sea_orm::Statement::from_string(
            sea_orm::DatabaseBackend::Postgres,
            format!(
                "SELECT count(*)::bigint AS count FROM episode e JOIN season s ON s.id=e.season_id JOIN series r ON r.id=s.series_id WHERE r.id='{series_id}' AND r.status='published' AND e.status='published'"
            ),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "count")
        .unwrap();
    assert_eq!(effective_count, 0);

    let added = add_season(&app, &cookie, &csrf, &series_id, 6, 2).await;
    assert_eq!(added.status(), StatusCode::CREATED);
    assert_eq!(body(added).await["version"], 7);
    let republished = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/publish"),
        json!({"version":7}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(republished.status(), StatusCode::OK);
    let republished = body(republished).await;
    assert_eq!(republished["version"], 8);
    assert_eq!(
        republished["seasons"][0]["episodes"][0]["status"],
        "published"
    );
}

// Catches episode lost updates, cross-season confusion, and duplicate-number races.
#[tokio::test]
/// 验证单集写入使用单集版本并将父剧版本递增一次。
async fn episode_writes_use_episode_versions_and_bump_the_parent_version_once() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Concurrent episodes").await;
    let series_id = created["id"].as_str().unwrap().to_owned();
    let hierarchy = body(add_season(&app, &cookie, &csrf, &series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap().to_owned();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (&series_id, &season_id), 2, 1, "One").await).await;
    let first_episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (&series_id, &season_id), 3, 2, "Two").await).await;
    let second_episode_id = hierarchy["seasons"][0]["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|episode| episode["number"] == 2)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let first_path =
        format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{first_episode_id}");
    let first = write(
        &app,
        "PATCH",
        &first_path,
        json!({"version":1,"name":"first"}),
        &cookie,
        &csrf,
    );
    let second = write(
        &app,
        "PATCH",
        &first_path,
        json!({"version":1,"name":"second"}),
        &cookie,
        &csrf,
    );
    let (first, second) = tokio::join!(first, second);
    let mut statuses = [first.status(), second.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(
        episode::Entity::find_by_id(first_episode_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        2
    );
    assert_eq!(
        series::Entity::find_by_id(series_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        5
    );

    let one = write(
        &app,
        "PATCH",
        &first_path,
        json!({"version":2,"number":3}),
        &cookie,
        &csrf,
    );
    let two_path =
        format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{second_episode_id}");
    let two = write(
        &app,
        "PATCH",
        &two_path,
        json!({"version":1,"number":3}),
        &cookie,
        &csrf,
    );
    let (one, two) = tokio::join!(one, two);
    let mut statuses = [one.status(), two.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(
        series::Entity::find_by_id(series_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        6
    );

    let other = create_series(&app, &cookie, &csrf, "Other").await;
    let other_id = other["id"].as_str().unwrap();
    let other_hierarchy = body(add_season(&app, &cookie, &csrf, other_id, 1, 1).await).await;
    let other_season_id = other_hierarchy["seasons"][0]["id"].as_str().unwrap();
    assert_eq!(
        write(
            &app,
            "PATCH",
            &format!(
                "/api/admin/series/{other_id}/seasons/{other_season_id}/episodes/{first_episode_id}"
            ),
            json!({"version":2,"name":"Wrong hierarchy"}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
}

// Catches non-atomic cascades and media metadata surviving a successful content-tree delete.
#[tokio::test]
/// 验证父级和单集删除与其媒体删除保持原子性。
async fn parent_and_episode_deletion_are_atomic_with_media_deletion() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Delete tree").await;
    let series_id = created["id"].as_str().unwrap().to_owned();
    let hierarchy = body(add_season(&app, &cookie, &csrf, &series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap().to_owned();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (&series_id, &season_id), 2, 1, "One").await).await;
    let (_, first_episode_id) = hierarchy_ids(&hierarchy).await;
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (&series_id, &season_id), 3, 2, "Two").await).await;
    let second_episode_id = hierarchy["seasons"][0]["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|value| value["number"] == 2)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let poster = create_asset(&db, root.as_ref(), "poster", "image/png").await;
    let exclusive_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    let second_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_series_poster(&db, series_id.parse().unwrap(), poster.id).await;
    attach_episode_video(&db, first_episode_id.parse().unwrap(), exclusive_video.id).await;
    attach_episode_video(&db, second_episode_id.parse().unwrap(), second_video.id).await;

    let deleted = write(
        &app,
        "DELETE",
        &format!("/api/admin/series/{series_id}"),
        json!({"version":4}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(body(deleted).await, json!({"deleted_media_count":3}));
    assert!(
        series::Entity::find_by_id(series_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        season::Entity::find()
            .filter(season::Column::SeriesId.eq(series_id.parse::<Uuid>().unwrap()))
            .count(&db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(episode::Entity::find().count(&db).await.unwrap(), 0);
    for asset in [&poster, &exclusive_video, &second_video] {
        assert!(
            media_asset::Entity::find_by_id(asset.id)
                .one(&db)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!root.as_ref().join(&asset.storage_key).exists());
    }

    let rollback = create_series(&app, &cookie, &csrf, "Rollback tree").await;
    let rollback_id = rollback["id"].as_str().unwrap().to_owned();
    let rollback_hierarchy = body(add_season(&app, &cookie, &csrf, &rollback_id, 1, 1).await).await;
    let rollback_season_id = rollback_hierarchy["seasons"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let rollback_hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (&rollback_id, &rollback_season_id),
            2,
            1,
            "Rollback episode",
        )
        .await,
    )
    .await;
    let rollback_episode_id = rollback_hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let rollback_poster = create_asset(&db, root.as_ref(), "poster", "image/png").await;
    let rollback_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_series_poster(&db, rollback_id.parse().unwrap(), rollback_poster.id).await;
    attach_episode_video(&db, rollback_episode_id.parse().unwrap(), rollback_video.id).await;
    // reject_series_media_delete 在资产删除前抛错，验证整剧级联删除会回滚层级并恢复暂存媒体。
    db.execute_unprepared(
        "CREATE FUNCTION reject_series_media_delete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'forced media delete failure'; END $$; CREATE TRIGGER reject_series_media_delete BEFORE DELETE ON media_asset FOR EACH ROW EXECUTE FUNCTION reject_series_media_delete()",
    )
    .await
    .unwrap();
    let rejected = write(
        &app,
        "DELETE",
        &format!("/api/admin/series/{rollback_id}"),
        json!({"version":3}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body(rejected).await["code"], "media_delete_failed");
    assert!(
        series::Entity::find_by_id(rollback_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        episode::Entity::find_by_id(rollback_episode_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .is_some()
    );
    for asset in [&rollback_poster, &rollback_video] {
        assert!(
            media_asset::Entity::find_by_id(asset.id)
                .one(&db)
                .await
                .unwrap()
                .is_some()
        );
        assert!(root.as_ref().join(&asset.storage_key).is_file());
    }
}

// Catches concurrent independent tree deletes violating the global storage serialization order.
#[tokio::test]
/// 验证并发删除剧集无死锁且移除各自独占媒体。
async fn concurrent_series_deletes_remove_each_owned_asset_without_deadlock() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let first_asset = create_asset(&db, root.as_ref(), "poster", "image/png").await;
    let second_asset = create_asset(&db, root.as_ref(), "poster", "image/png").await;
    let first = series::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("First shared owner".into()),
        synopsis: Set(String::new()),
        poster_asset_id: Set(Some(first_asset.id)),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let second = series::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Second shared owner".into()),
        synopsis: Set(String::new()),
        poster_asset_id: Set(Some(second_asset.id)),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let first_db = db.clone();
    let second_db = db.clone();
    let first_storage = storage.clone();
    let second_storage = storage;
    // 并发删除两部各自拥有媒体的剧集，验证全局变更锁能串行收尾且不会造成死锁。
    let first_delete = tokio::spawn(async move {
        series_service::delete_series(&first_db, &first_storage, first.id, 1).await
    });
    // 第二个任务争用同一存储锁，两个结果都必须在超时前完成并各清理一个资产。
    let second_delete = tokio::spawn(async move {
        series_service::delete_series(&second_db, &second_storage, second.id, 1).await
    });
    let (first_result, second_result) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(first_delete, second_delete)
    })
    .await
    .unwrap();
    assert_eq!(first_result.unwrap().unwrap().deleted_media_count, 1);
    assert_eq!(second_result.unwrap().unwrap().deleted_media_count, 1);

    assert_eq!(series::Entity::find().count(&db).await.unwrap(), 0);
    for asset in [&first_asset, &second_asset] {
        assert!(
            media_asset::Entity::find_by_id(asset.id)
                .one(&db)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!root.as_ref().join(&asset.storage_key).exists());
    }
}

// Catches freezing descendant lifecycles merely because their containing series is archived.
#[tokio::test]
/// 验证剧集归档后各子项保留独立生命周期。
async fn archived_series_preserves_independent_child_lifecycles() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Archived parent").await;
    let series_id = created["id"].as_str().unwrap().to_owned();
    let hierarchy = body(add_season(&app, &cookie, &csrf, &series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap().to_owned();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (&series_id, &season_id),
            2,
            1,
            "First published",
        )
        .await,
    )
    .await;
    let first_episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (&series_id, &season_id),
            3,
            2,
            "Remaining published",
        )
        .await,
    )
    .await;
    let second_episode_id = hierarchy["seasons"][0]["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|episode| episode["number"] == 2)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let poster = create_asset(&db, root.as_ref(), "poster", "image/png").await;
    let first_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    let second_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_series_poster(&db, series_id.parse().unwrap(), poster.id).await;
    attach_episode_video(&db, first_episode_id.parse().unwrap(), first_video.id).await;
    attach_episode_video(&db, second_episode_id.parse().unwrap(), second_video.id).await;

    for episode_id in [&first_episode_id, &second_episode_id] {
        assert_eq!(
            write(
                &app,
                "POST",
                &format!(
                    "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/publish"
                ),
                json!({"version":1}),
                &cookie,
                &csrf,
            )
            .await
            .status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        write(
            &app,
            "POST",
            &format!("/api/admin/series/{series_id}/publish"),
            json!({"version":6}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::OK
    );
    let archived = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/archive"),
        json!({"version":7}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    assert_eq!(body(archived).await["version"], 8);
    assert_eq!(
        write(
            &app,
            "PATCH",
            &format!("/api/admin/series/{series_id}"),
            json!({"version":8,"name":"Still read only"}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );

    let hierarchy = body(add_season(&app, &cookie, &csrf, &series_id, 8, 2).await).await;
    assert_eq!(hierarchy["version"], 9);
    let draft_season_id = hierarchy["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["number"] == 2)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (&series_id, &draft_season_id),
            9,
            1,
            "Archived-parent draft",
        )
        .await,
    )
    .await;
    assert_eq!(hierarchy["version"], 10);
    let draft_episode_id = hierarchy["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|season| season["id"] == draft_season_id)
        .unwrap()["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let draft_episode_path = format!(
        "/api/admin/series/{series_id}/seasons/{draft_season_id}/episodes/{draft_episode_id}"
    );
    let edited = write(
        &app,
        "PATCH",
        &draft_episode_path,
        json!({"version":1,"name":"Editable under archive"}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(edited.status(), StatusCode::OK);
    assert_eq!(body(edited).await["series_version"], 11);
    assert_eq!(
        write(
            &app,
            "DELETE",
            &draft_episode_path,
            json!({"version":2}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::OK
    );
    let renumbered = write(
        &app,
        "PATCH",
        &format!("/api/admin/series/{series_id}/seasons/{draft_season_id}"),
        json!({"version":12,"number":3}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(renumbered.status(), StatusCode::OK);
    assert_eq!(body(renumbered).await["version"], 13);
    assert_eq!(
        write(
            &app,
            "DELETE",
            &format!("/api/admin/series/{series_id}/seasons/{draft_season_id}"),
            json!({"version":13}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::OK
    );

    for (method, payload) in [
        ("PATCH", json!({"version":14,"number":4})),
        ("DELETE", json!({"version":14})),
    ] {
        assert_eq!(
            write(
                &app,
                method,
                &format!("/api/admin/series/{series_id}/seasons/{season_id}"),
                payload,
                &cookie,
                &csrf,
            )
            .await
            .status(),
            StatusCode::CONFLICT
        );
    }

    let first_episode_path =
        format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{first_episode_id}");
    let episode_archived = write(
        &app,
        "POST",
        &format!("{first_episode_path}/archive"),
        json!({"version":2}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(episode_archived.status(), StatusCode::OK);
    assert_eq!(body(episode_archived).await["series_version"], 15);
    let episode_draft = write(
        &app,
        "POST",
        &format!("{first_episode_path}/draft"),
        json!({"version":3}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(episode_draft.status(), StatusCode::OK);
    assert_eq!(body(episode_draft).await["series_version"], 16);
    assert_eq!(
        write(
            &app,
            "DELETE",
            &first_episode_path,
            json!({"version":4}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::OK
    );

    let republished = write(
        &app,
        "POST",
        &format!("/api/admin/series/{series_id}/publish"),
        json!({"version":17}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(republished.status(), StatusCode::OK);
    let republished = body(republished).await;
    assert_eq!(republished["version"], 18);
    assert_eq!(
        republished["seasons"][0]["episodes"][0]["id"],
        second_episode_id
    );
    assert_eq!(
        republished["seasons"][0]["episodes"][0]["status"],
        "published"
    );
}

// Catches delete confirmation flattening the hierarchy or using stale detail data.
#[tokio::test]
/// 验证删除剧集时后续暂存失败会恢复全部媒体。
async fn series_delete_restores_all_media_when_a_later_stage_fails() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Stage rollback series").await;
    let series_id = created["id"].as_str().unwrap();
    let first = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let first_season = first["seasons"][0]["id"].as_str().unwrap();
    let first = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (series_id, first_season),
            2,
            1,
            "First",
        )
        .await,
    )
    .await;
    let first_episode = first["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let second = body(add_season(&app, &cookie, &csrf, series_id, 3, 2).await).await;
    let second_season = second["seasons"][1]["id"].as_str().unwrap();
    let second = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (series_id, second_season),
            4,
            1,
            "Second",
        )
        .await,
    )
    .await;
    let second_episode = second["seasons"][1]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let poster = create_asset(&db, root.as_ref(), "poster", "image/png").await;
    let first_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    let second_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_series_poster(&db, series_id.parse().unwrap(), poster.id).await;
    attach_episode_video(&db, first_episode, first_video.id).await;
    attach_episode_video(&db, second_episode, second_video.id).await;
    let storage = LocalMediaStorage::initialize_with_hooks(
        root.as_ref(),
        Arc::new(FailSecondStage {
            stages: AtomicUsize::new(0),
        }),
    )
    .await
    .unwrap();

    let error = series_service::delete_series(&db, &storage, series_id.parse().unwrap(), 5)
        .await
        .unwrap_err();
    let response = axum::response::IntoResponse::into_response(error);
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body(response).await["code"], "media_delete_failed");
    assert!(
        series::Entity::find_by_id(series_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .is_some()
    );
    for asset in [&poster, &first_video, &second_video] {
        assert!(
            media_asset::Entity::find_by_id(asset.id)
                .one(&db)
                .await
                .unwrap()
                .is_some()
        );
        assert!(root.as_ref().join(&asset.storage_key).is_file());
    }
}

#[tokio::test]
/// 验证删除季时后续暂存失败会恢复全部视频。
async fn season_delete_restores_all_videos_when_a_later_stage_fails() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Stage rollback season").await;
    let series_id = created["id"].as_str().unwrap();
    let hierarchy = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 2, 1, "One").await).await;
    let first = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 3, 2, "Two").await).await;
    let second = hierarchy["seasons"][0]["episodes"][1]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let first_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    let second_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_episode_video(&db, first, first_video.id).await;
    attach_episode_video(&db, second, second_video.id).await;
    let storage = LocalMediaStorage::initialize_with_hooks(
        root.as_ref(),
        Arc::new(FailSecondStage {
            stages: AtomicUsize::new(0),
        }),
    )
    .await
    .unwrap();

    let error = series_service::delete_season(
        &db,
        &storage,
        series_service::DeleteSeasonCommand {
            series_id: series_id.parse().unwrap(),
            season_id: season_id.parse().unwrap(),
            expected_series_version: 4,
        },
    )
    .await
    .unwrap_err();
    let response = axum::response::IntoResponse::into_response(error);
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body(response).await["code"], "media_delete_failed");
    assert!(
        season::Entity::find_by_id(season_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(episode::Entity::find().count(&db).await.unwrap(), 2);
    for asset in [&first_video, &second_video] {
        assert!(
            media_asset::Entity::find_by_id(asset.id)
                .one(&db)
                .await
                .unwrap()
                .is_some()
        );
        assert!(root.as_ref().join(&asset.storage_key).is_file());
    }
}

#[cfg(unix)]
#[tokio::test]
/// 验证删除单集的数据库提交后收尾失败会报告错误。
async fn episode_delete_reports_finish_failure_after_the_database_commit() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Finish failure episode").await;
    let series_id = created["id"].as_str().unwrap();
    let hierarchy = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 2, 1, "One").await).await;
    let episode_id: Uuid = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_episode_video(&db, episode_id, video.id).await;
    let storage = LocalMediaStorage::initialize_with_hooks(
        root.as_ref(),
        Arc::new(MakeOperationReadOnlyAfterStage {
            root: root.as_ref().to_owned(),
        }),
    )
    .await
    .unwrap();

    let error = series_service::delete_episode(
        &db,
        &storage,
        series_service::DeleteEpisodeCommand {
            series_id: series_id.parse().unwrap(),
            season_id: season_id.parse().unwrap(),
            episode_id,
            expected_episode_version: 1,
        },
    )
    .await
    .unwrap_err();
    let response = axum::response::IntoResponse::into_response(error);
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body(response).await["code"],
        "media_delete_finalization_failed"
    );
    assert!(
        episode::Entity::find_by_id(episode_id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        media_asset::Entity::find_by_id(video.id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    let operation = std::fs::read_dir(root.as_ref().join(".operations"))
        .unwrap()
        .next()
        .expect("the failed operation remains")
        .unwrap()
        .path();
    assert!(operation.join("manifest.json").is_file());
    assert!(operation.join("00000000.data").is_file());
    std::fs::set_permissions(operation, std::fs::Permissions::from_mode(0o700)).unwrap();
}

// Catches delete confirmation flattening the hierarchy or using stale detail data.
#[tokio::test]
/// 验证删除影响统计当前层级且删除清理相应媒体。
async fn delete_impact_counts_the_live_hierarchy_and_delete_cleans_its_media() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Impact series").await;
    let series_id = created["id"].as_str().unwrap();
    let hierarchy = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 2, 1, "First").await).await;
    let first_episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 3, 2, "Second").await).await;
    let second_episode_id = hierarchy["seasons"][0]["episodes"][1]["id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let hierarchy = body(add_season(&app, &cookie, &csrf, series_id, 4, 2).await).await;
    let second_season_id = hierarchy["seasons"][1]["id"].as_str().unwrap();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (series_id, second_season_id),
            5,
            1,
            "Third",
        )
        .await,
    )
    .await;
    let third_episode_id = hierarchy["seasons"][1]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let poster = create_asset(&db, root.as_ref(), "poster", "image/png").await;
    let first_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    let second_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    let third_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_series_poster(&db, series_id.parse().unwrap(), poster.id).await;
    attach_episode_video(&db, first_episode_id, first_video.id).await;
    attach_episode_video(&db, second_episode_id, second_video.id).await;
    attach_episode_video(&db, third_episode_id, third_video.id).await;

    let impact = request(
        &app,
        "GET",
        &format!("/api/admin/series/{series_id}/delete-impact"),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(impact.status(), StatusCode::OK);
    assert_eq!(
        body(impact).await,
        json!({
            "name":"Impact series", "version":6, "season_count":2, "episode_count":3,
            "media_count":4
        })
    );
    assert_eq!(
        write(
            &app,
            "DELETE",
            &format!("/api/admin/series/{series_id}"),
            json!({"version":5}),
            &cookie,
            &csrf
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let deleted = write(
        &app,
        "DELETE",
        &format!("/api/admin/series/{series_id}"),
        json!({"version":6}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(body(deleted).await, json!({"deleted_media_count":4}));
    for asset in [&poster, &first_video, &second_video, &third_video] {
        assert!(
            media_asset::Entity::find_by_id(asset.id)
                .one(&db)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!root.as_ref().join(&asset.storage_key).exists());
    }
}

#[tokio::test]
/// 验证删除季在响应前同步移除多个单集视频。
async fn season_delete_removes_multiple_episode_videos_synchronously() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Child cleanup").await;
    let series_id = created["id"].as_str().unwrap();
    let hierarchy = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 2, 1, "One").await).await;
    let first = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 3, 2, "Two").await).await;
    let second = hierarchy["seasons"][0]["episodes"][1]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let first_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    let second_video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_episode_video(&db, first, first_video.id).await;
    attach_episode_video(&db, second, second_video.id).await;
    let season_impact = request(
        &app,
        "GET",
        &format!("/api/admin/series/{series_id}/seasons/{season_id}/delete-impact"),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(season_impact.status(), StatusCode::OK);
    assert_eq!(
        body(season_impact).await,
        json!({"display_name":"第 1 季","version":4,"season_count":1,"episode_count":2,"media_count":2})
    );
    let episode_impact = request(
        &app,
        "GET",
        &format!(
            "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{first}/delete-impact"
        ),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(episode_impact.status(), StatusCode::OK);
    assert_eq!(
        body(episode_impact).await,
        json!({"display_name":"One","version":1,"season_count":0,"episode_count":1,"media_count":1})
    );
    let deleted = write(
        &app,
        "DELETE",
        &format!("/api/admin/series/{series_id}/seasons/{season_id}"),
        json!({"version":4}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(body(deleted).await, json!({"deleted_media_count":2}));
    for asset in [&first_video, &second_video] {
        assert!(
            media_asset::Entity::find_by_id(asset.id)
                .one(&db)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!root.as_ref().join(&asset.storage_key).exists());
    }
}

#[tokio::test]
/// 验证删除单集在响应前同步移除其视频。
async fn episode_delete_removes_its_video_synchronously() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Preview race").await;
    let series_id = created["id"].as_str().unwrap();
    let hierarchy = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 2, 1, "One").await).await;
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap();
    let asset = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_episode_video(&db, episode_id.parse().unwrap(), asset.id).await;

    let impact = request(
        &app,
        "GET",
        &format!(
            "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/delete-impact"
        ),
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    assert_eq!(impact.status(), StatusCode::OK);
    assert_eq!(
        body(impact).await,
        json!({"display_name":"One","version":1,"season_count":0,"episode_count":1,"media_count":1})
    );
    let deleted = write(
        &app,
        "DELETE",
        &format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}"),
        json!({"version":1}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(body(deleted).await, json!({"deleted_media_count":1}));
    assert!(
        media_asset::Entity::find_by_id(asset.id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!root.as_ref().join(asset.storage_key).exists());
}

// Catches malformed identifiers being confused with absent series resources.
#[tokio::test]
/// 验证无效和不存在的剧集标识按一致规则映射错误。
async fn invalid_and_missing_series_identifiers_are_mapped_consistently() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db, &config(root.as_ref())).await.unwrap();
    let (cookie, _) = credentials(&app).await;
    assert_eq!(
        request(
            &app,
            "GET",
            "/api/admin/series/not-a-uuid",
            json!(null),
            Some(&cookie),
            None,
            None,
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &app,
            "GET",
            &format!("/api/admin/series/{}", Uuid::new_v4()),
            json!(null),
            Some(&cookie),
            None,
            None,
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
}

// Catches bypassing the archived-to-draft edit gate or deleting currently published content.
#[tokio::test]
/// 验证单集与剧集归档、草稿转换控制编辑和删除。
async fn episode_and_series_archived_draft_transitions_gate_editing_and_deletion() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "Transition gates").await;
    let series_id = created["id"].as_str().unwrap().to_owned();
    let hierarchy = body(add_season(&app, &cookie, &csrf, &series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap().to_owned();
    let hierarchy = body(
        add_episode(
            &app,
            &cookie,
            &csrf,
            (&series_id, &season_id),
            2,
            1,
            "Pilot",
        )
        .await,
    )
    .await;
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_episode_video(&db, episode_id.parse().unwrap(), video.id).await;

    assert_eq!(
        write(
            &app,
            "POST",
            &format!(
                "/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}/publish"
            ),
            json!({"version":1}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::OK
    );
    let episode_path =
        format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}");
    assert_eq!(
        write(
            &app,
            "PATCH",
            &episode_path,
            json!({"version":2,"name":"Published edit"}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        write(
            &app,
            "DELETE",
            &episode_path,
            json!({"version":2}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let archived = write(
        &app,
        "POST",
        &format!("{episode_path}/archive"),
        json!({"version":2}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    let archived = body(archived).await;
    assert_eq!(archived["episode"]["status"], "archived");
    assert_eq!(archived["episode"]["version"], 3);
    assert_eq!(archived["series_version"], 5);
    let repeated = write(
        &app,
        "POST",
        &format!("{episode_path}/archive"),
        json!({"version":2}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(repeated.status(), StatusCode::OK);
    assert_eq!(body(repeated).await["series_version"], 5);
    assert_eq!(
        write(
            &app,
            "PATCH",
            &episode_path,
            json!({"version":3,"name":"Archived edit"}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let draft = write(
        &app,
        "POST",
        &format!("{episode_path}/draft"),
        json!({"version":3}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(draft.status(), StatusCode::OK);
    let draft = body(draft).await;
    assert_eq!(draft["episode"]["status"], "draft");
    assert_eq!(draft["episode"]["version"], 4);
    assert_eq!(draft["series_version"], 6);
    let edited = write(
        &app,
        "PATCH",
        &episode_path,
        json!({"version":4,"name":"  Editable again  ","duration_seconds":42}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(edited.status(), StatusCode::OK);
    let edited = body(edited).await;
    assert_eq!(edited["episode"]["name"], "Editable again");
    assert_eq!(edited["episode"]["version"], 5);
    assert_eq!(edited["series_version"], 7);
    assert_eq!(
        write(
            &app,
            "DELETE",
            &episode_path,
            json!({"version":5}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        series::Entity::find_by_id(series_id.parse::<Uuid>().unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        8
    );

    let published = create_series(&app, &cookie, &csrf, "Published delete gate").await;
    let published_id = published["id"].as_str().unwrap().to_owned();
    db.execute_unprepared(&format!(
        "UPDATE series SET status='published' WHERE id='{published_id}'"
    ))
    .await
    .unwrap();
    assert_eq!(
        write(
            &app,
            "DELETE",
            &format!("/api/admin/series/{published_id}"),
            json!({"version":1}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let archived = write(
        &app,
        "POST",
        &format!("/api/admin/series/{published_id}/archive"),
        json!({"version":1}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
    assert_eq!(body(archived).await["version"], 2);
    assert_eq!(
        write(
            &app,
            "PATCH",
            &format!("/api/admin/series/{published_id}"),
            json!({"version":2,"name":"Archived edit"}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let draft = write(
        &app,
        "POST",
        &format!("/api/admin/series/{published_id}/draft"),
        json!({"version":2}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(draft.status(), StatusCode::OK);
    assert_eq!(body(draft).await["version"], 3);
    assert_eq!(
        write(
            &app,
            "DELETE",
            &format!("/api/admin/series/{published_id}"),
            json!({"version":3}),
            &cookie,
            &csrf,
        )
        .await
        .status(),
        StatusCode::OK
    );
}

#[tokio::test]
/// 验证创建剧集要求显式访问范围并返回该范围。
async fn private_series_creation_requires_explicit_scope_and_returns_it() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let missing = write(
        &app,
        "POST",
        "/api/admin/series",
        json!({"name":"Missing scope"}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(missing.status(), StatusCode::UNPROCESSABLE_ENTITY);
    for is_private in [false, true] {
        let created = write(
            &app,
            "POST",
            "/api/admin/series",
            json!({"name":"Explicit scope","is_private":is_private}),
            &cookie,
            &csrf,
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let created = body(created).await;
        assert_eq!(created["is_private"], is_private);
        let detail = request(
            &app,
            "GET",
            &format!("/api/admin/series/{}", created["id"].as_str().unwrap()),
            json!(null),
            Some(&cookie),
            None,
            None,
        )
        .await;
        assert_eq!(detail.status(), StatusCode::OK);
        assert_eq!(body(detail).await["is_private"], is_private);
    }
}

#[tokio::test]
/// 验证剧集私密切换独立于生命周期并拒绝过期版本。
async fn private_series_switch_is_independent_of_lifecycle_and_rejects_stale_versions() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    for status in ["draft", "published", "archived"] {
        let id = Uuid::new_v4();
        db.execute_unprepared(&format!("INSERT INTO series (id,name,status,version,published_at,archived_at) VALUES ('{id}','Scope test','{status}',3,'2026-01-01T00:00:00Z','2026-01-02T00:00:00Z')")).await.unwrap();
        let uri = format!("/api/admin/series/{id}/privacy");
        let before = series::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let updated = write(
            &app,
            "PUT",
            &uri,
            json!({"version":3,"is_private":true}),
            &cookie,
            &csrf,
        )
        .await;
        assert_eq!(updated.status(), StatusCode::OK, "{status}");
        let updated = body(updated).await;
        assert_eq!(updated["is_private"], true);
        assert_eq!(updated["version"], 4);
        assert_eq!(updated["status"], status);
        let after = series::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert!(after.updated_at > before.updated_at);
        assert_eq!(after.published_at, before.published_at);
        assert_eq!(after.archived_at, before.archived_at);
        let stale = write(
            &app,
            "PUT",
            &uri,
            json!({"version":3,"is_private":false}),
            &cookie,
            &csrf,
        )
        .await;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        let unchanged = series::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert!(unchanged.is_private);
        assert_eq!(unchanged.version, 4);
        let updated = write(
            &app,
            "PUT",
            &uri,
            json!({"version":4,"is_private":false}),
            &cookie,
            &csrf,
        )
        .await;
        assert_eq!(updated.status(), StatusCode::OK);
        let updated = body(updated).await;
        assert_eq!(updated["is_private"], false);
        assert_eq!(updated["version"], 5);
    }
    let missing = write(
        &app,
        "PUT",
        &format!("/api/admin/series/{}/privacy", Uuid::new_v4()),
        json!({"version":1,"is_private":true}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let invalid = write(
        &app,
        "PUT",
        "/api/admin/series/not-a-uuid/privacy",
        json!({"version":1,"is_private":true}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
/// 验证并发切换剧集私密范围时只有一个版本获胜。
async fn private_series_concurrent_switch_has_exactly_one_winner() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let id = Uuid::new_v4();
    db.execute_unprepared(&format!(
        "INSERT INTO series (id,name,version) VALUES ('{id}','Concurrent scope',1)"
    ))
    .await
    .unwrap();
    let uri = format!("/api/admin/series/{id}/privacy");
    let (first, second) = tokio::join!(
        write(
            &app,
            "PUT",
            &uri,
            json!({"version":1,"is_private":true}),
            &cookie,
            &csrf
        ),
        write(
            &app,
            "PUT",
            &uri,
            json!({"version":1,"is_private":false}),
            &cookie,
            &csrf
        )
    );
    let mut statuses = [first.status().as_u16(), second.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    let winner = if first.status() == StatusCode::OK {
        body(first).await
    } else {
        body(second).await
    };
    let stored = series::Entity::find_by_id(id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.version, 2);
    assert_eq!(winner["is_private"], stored.is_private);
    let invalid = write(
        &app,
        "PUT",
        &uri,
        json!({"version":0,"is_private":true}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let missing = write(&app, "PUT", &uri, json!({"version":2}), &cookie, &csrf).await;
    assert_eq!(missing.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let unauthorized = request(
        &app,
        "PUT",
        &uri,
        json!({"version":2,"is_private":true}),
        None,
        None,
        Some("https://harbor.test"),
    )
    .await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
/// 验证私密范围保存在剧集父级而不复制到子项字段或版本。
async fn private_series_scope_stays_on_parent_without_child_fields_or_versions() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = write(
        &app,
        "POST",
        "/api/admin/series",
        json!({"name":"Private hierarchy","is_private":true}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = body(created).await;
    let series_id = created["id"].as_str().unwrap();
    let hierarchy = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap();
    let added =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 2, 1, "First").await).await;
    assert_eq!(added["version"], 3);
    let switched = write(
        &app,
        "PUT",
        &format!("/api/admin/series/{series_id}/privacy"),
        json!({"version":3,"is_private":false}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(switched.status(), StatusCode::OK);
    let detail = body(switched).await;
    assert_eq!(detail["is_private"], false);
    assert_eq!(detail["version"], 4);
    assert!(detail["seasons"][0].get("is_private").is_none());
    assert!(
        detail["seasons"][0]["episodes"][0]
            .get("is_private")
            .is_none()
    );
    assert_eq!(detail["seasons"][0]["episodes"][0]["version"], 1);
}

// Catches administrator DTO regressions, discarded episode duration, and unintended parent bumps.
#[tokio::test]
/// 验证管理员创建剧集忽略 MCP 元数据且单集时长可选。
async fn admin_series_create_ignores_mcp_metadata_and_episode_duration_is_optional() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let response = write(
        &app,
        "POST",
        "/api/admin/series",
        json!({"name":"Legacy series", "is_private":false, "year":0,
            "genre_ids":["bad-id"], "staged_poster_token":"not-a-token"}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let result = body(response).await;
    assert_eq!(result["is_private"], false);
    assert!(result["poster"].is_null());
    assert!(result["year"].is_null());
    assert_eq!(result["genres"], json!([]));
    let id = result["id"].as_str().unwrap();
    let result = body(add_season(&app, &cookie, &csrf, id, 1, 1).await).await;
    let season = result["seasons"][0]["id"].as_str().unwrap();
    let path = format!("/api/admin/series/{id}/seasons/{season}/episodes");
    for (field, value) in [
        ("version", json!(0)),
        ("number", json!(0)),
        ("name", json!(" ")),
    ] {
        let mut invalid = json!({"version":2,"number":1,"name":"Episode","duration_seconds":60});
        invalid[field] = value;
        assert_eq!(
            write(&app, "POST", &path, invalid, &cookie, &csrf)
                .await
                .status(),
            StatusCode::BAD_REQUEST,
        );
    }
    for duration in [0, -1] {
        assert_eq!(
            write(
                &app,
                "POST",
                &path,
                json!({"version":2,"number":1,"name":"Invalid","duration_seconds":duration}),
                &cookie,
                &csrf
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let response = write(
        &app,
        "POST",
        &path,
        json!({"version":2,"number":1,"name":"Duration","duration_seconds":60}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let result = body(response).await;
    assert_eq!(result["version"], 3);
    assert_eq!(result["seasons"][0]["episodes"][0]["duration_seconds"], 60);
    assert_eq!(result["seasons"][0]["episodes"][0]["version"], 1);
    let response = write(
        &app,
        "POST",
        &path,
        json!({"version":3,"number":2,"name":"Legacy"}),
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let result = body(response).await;
    assert_eq!(result["version"], 4);
    assert!(result["seasons"][0]["episodes"][1]["duration_seconds"].is_null());
}

/// 读取单集后新增兄弟集会推进父版本，携带旧父版本的归档不能生效。
#[tokio::test]
async fn episode_series_precondition_prevents_archive_after_sibling_creation() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let created = create_series(&app, &cookie, &csrf, "并发归档").await;
    let series_id = created["id"].as_str().unwrap();
    let hierarchy = body(add_season(&app, &cookie, &csrf, series_id, 1, 1).await).await;
    let season_id = hierarchy["seasons"][0]["id"].as_str().unwrap();
    let hierarchy =
        body(add_episode(&app, &cookie, &csrf, (series_id, season_id), 2, 1, "原集").await).await;
    let episode_id = hierarchy["seasons"][0]["episodes"][0]["id"]
        .as_str()
        .unwrap();
    let video = create_asset(&db, root.as_ref(), "video", "video/mp4").await;
    attach_episode_video(&db, episode_id.parse().unwrap(), video.id).await;
    let path = format!("/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}");
    let published = body(
        write(
            &app,
            "POST",
            &format!("{path}/publish"),
            json!({"version":1}),
            &cookie,
            &csrf,
        )
        .await,
    )
    .await;
    assert_eq!(published["series_version"], 4);
    assert_eq!(
        add_episode(&app, &cookie, &csrf, (series_id, season_id), 4, 2, "兄弟集")
            .await
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        write(
            &app,
            "POST",
            &format!("{path}/archive"),
            json!({"version":2,"series_version":4}),
            &cookie,
            &csrf
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    let current =
        body(request(&app, "GET", &path, Value::Null, Some(&cookie), None, None).await).await;
    assert_eq!(current["episode"], published["episode"]);
    assert_eq!(current["series_version"], 5);
    let archived = body(
        write(
            &app,
            "POST",
            &format!("{path}/archive"),
            json!({"version":2,"series_version":5}),
            &cookie,
            &csrf,
        )
        .await,
    )
    .await;
    assert_eq!(archived["episode"]["status"], "archived");
    assert_eq!(archived["episode"]["version"], 3);
    assert_eq!(archived["series_version"], 6);
}

/// 在父详情已读取、季表仍受阻时原子更新父子，单集回查只能返回实际共存的一组版本和名称。
#[tokio::test]
async fn episode_detail_reads_one_snapshot_across_concurrent_parent_and_child_changes() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, _) = credentials(&app).await;
    let (parent, season, episode) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sql(&db, &format!(
        "INSERT INTO series (id,name,version) VALUES ('{parent}','父剧',3);
         INSERT INTO season (id,series_id,number) VALUES ('{season}','{parent}',1);
         INSERT INTO episode (id,season_id,number,name,version) VALUES ('{episode}','{season}',1,'修改前',1)"
    )).await;
    let path = format!("/api/admin/series/{parent}/seasons/{season}/episodes/{episode}");
    let writer = db.begin().await.unwrap();
    writer
        .execute_unprepared("LOCK TABLE season IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let app_read = app.clone();
    let read_cookie = cookie.clone();
    let read_path = path.clone();
    let read = tokio::spawn(async move {
        request(
            &app_read,
            "GET",
            &read_path,
            Value::Null,
            Some(&read_cookie),
            None,
            None,
        )
        .await
    });
    // 在当前写事务上观察读请求确实等待本事务的季表锁，再提交两张表的更新。
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let row = writer.query_one(Statement::from_string(DatabaseBackend::Postgres,
                "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype='relation' AND NOT granted
                 AND relation='season'::regclass AND pg_backend_pid()=ANY(pg_blocking_pids(pid))) AS waiting"
            )).await.unwrap().unwrap();
            if row.try_get::<bool>("", "waiting").unwrap() { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("单集详情未到达季表读取屏障");
    writer
        .execute_unprepared(&format!(
            "UPDATE series SET version=4 WHERE id='{parent}';
         UPDATE episode SET version=2,name='修改后' WHERE id='{episode}'"
        ))
        .await
        .unwrap();
    writer.commit().await.unwrap();
    let response = read.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let observed = body(response).await;
    let versions = json!([
        observed["series_version"],
        observed["episode"]["version"],
        observed["episode"]["name"]
    ]);
    assert!(
        [json!([3, 1, "修改前"]), json!([4, 2, "修改后"])].contains(&versions),
        "回查拼接了从未共存的父子版本和名称：{versions}"
    );
    let fresh =
        body(request(&app, "GET", &path, Value::Null, Some(&cookie), None, None).await).await;
    assert_eq!(fresh["series_version"], 4);
    assert_eq!(fresh["episode"]["version"], 2);
    assert_eq!(fresh["episode"]["name"], "修改后");
}
