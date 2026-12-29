use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    response::Response,
};
use movie_harbor_api::{
    app, auth,
    config::Config,
    entities::{admin_user, viewer_user},
    viewer_auth,
};
use sea_orm::{ConnectionTrait, EntityTrait};
use tower::ServiceExt;
mod support;

const SECRET: &str = "media-authorization-test-proxy-secret";

/// 在媒体授权测试前准备隔离数据库、代理配置及用户和管理员会话。
async fn setup() -> (support::TestDatabase, Router, String, String) {
    let db = support::TestDatabase::migrated("media_auth").await;
    db.execute_unprepared("INSERT INTO viewer_user (id, username, normalized_username, password_hash) VALUES ('70000000-0000-0000-0000-000000000001', 'Viewer', 'viewer', 'unused')").await.unwrap();
    let cfg = Config {
        listen_addr: "127.0.0.1:3000".parse().unwrap(),
        database_url: String::new(),
        media_dir: std::env::temp_dir().join(format!("media_auth_{}", uuid::Uuid::new_v4())),
        cookie_secure: true,
        public_origin: "https://harbor.test".into(),
        allow_insecure_lan_http: false,
        trust_proxy_headers: true,
        trusted_proxy_secret: Some(SECRET.into()),
        mcp_api_key_digest: None,
        max_upload_bytes: 1024,
        allowed_video_mime_types: vec!["video/mp4".into()],
        admin_name: Some("Admin".into()),
        admin_initial_password: Some("admin-password".into()),
    };
    let app = app::build(db.connection(), &cfg).await.unwrap();
    // 删除物理目录，使授权结果只取决于所有权与状态，而不依赖文件存在。
    std::fs::remove_dir_all(&cfg.media_dir).unwrap();
    let viewer = viewer_user::Entity::find()
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    let admin = admin_user::Entity::find().one(&*db).await.unwrap().unwrap();
    let viewer = viewer_auth::session::create(&*db, &viewer)
        .await
        .ok()
        .unwrap();
    let admin = auth::session::create(&*db, &admin).await.ok().unwrap();
    (
        db,
        app,
        format!("mh_viewer_session={viewer}"),
        format!("mh_session={admin}"),
    )
}

/// 按测试编号生成可预测的资产或内容标识。
fn id(number: u32) -> String {
    format!("71000000-0000-0000-0000-{number:012}")
}
/// 按测试编号和媒体类型生成符合规则的存储键。
fn key(number: u32, kind: &str) -> String {
    format!(
        "{kind}/ab/ab{number:030x}.{}",
        match kind {
            "poster" => "png",
            "subtitle" => "vtt",
            _ => "mp4",
        }
    )
}
/// 在授权矩阵准备阶段插入指定类型的媒体资产。
async fn asset(db: &support::TestDatabase, number: u32, kind: &str) {
    db.execute_unprepared(&format!("INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose) VALUES ('{}', '{}', 'fixture', '{}', 2, '{kind}')", id(number), key(number, kind), match kind { "poster" => "image/png", "subtitle" => "text/vtt", _ => "video/mp4" })).await.unwrap();
}
/// 以有效代理凭据发送授权请求，供正常授权场景使用。
async fn authorize(app: &Router, uri: &str, cookie: Option<&str>) -> Response {
    request(app, uri, cookie, &[("x-movie-harbor-proxy-token", SECRET)]).await
}
/// 使用指定 Cookie 和请求头调用授权路由，供代理凭据异常场景复用。
async fn request(
    app: &Router,
    uri: &str,
    cookie: Option<&str>,
    headers: &[(&str, &str)],
) -> Response {
    let mut builder = Request::builder()
        .uri("/api/media/authorize")
        .header("x-forwarded-uri", uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}
/// 在每个授权矩阵场景检查允许或隐藏结果及私有缓存策略。
async fn expect(app: &Router, uri: &str, cookie: Option<&str>, allowed: bool) {
    let response = authorize(app, uri, cookie).await;
    assert_eq!(
        response.status(),
        if allowed {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::NOT_FOUND
        },
        "{uri} cookie={}",
        cookie.is_some()
    );
    assert_eq!(response.headers()["cache-control"], "private, no-store");
}

/// 验证电影、剧集和单集媒体在不同生命周期、隐私范围及会话下的授权矩阵。
#[tokio::test]
async fn movie_and_series_media_follow_complete_authorization_matrix() {
    let (db, app, viewer, admin) = setup().await;
    let mut number = 1;
    for private in [false, true] {
        for (status, published_at) in [
            ("published", "CURRENT_TIMESTAMP"),
            ("draft", "NULL"),
            ("archived", "CURRENT_TIMESTAMP"),
            ("published", "NULL"),
        ] {
            for kind in ["poster", "video", "subtitle"] {
                asset(&db, number, kind).await;
                db.execute_unprepared(&format!("INSERT INTO movie (id, name, status, is_private, published_at, {kind}_asset_id) VALUES ('{}', 'Movie', '{status}', {private}, {published_at}, '{}')", id(number), id(number))).await.unwrap();
                let uri = format!("/media/{}", key(number, kind));
                let published = status == "published" && published_at != "NULL";
                expect(&app, &uri, None, published && !private).await;
                expect(&app, &uri, Some(&viewer), published).await;
                expect(&app, &uri, Some(&admin), true).await;
                // 清单、初始化片段和媒体分段继承同一视频的可见性。
                if kind == "video" {
                    for resource in ["master.m3u8", "init_1.mp4", "segment_1_001.m4s"] {
                        let hls = format!("{uri}.hls-v1/{resource}");
                        expect(&app, &hls, None, published && !private).await;
                        expect(&app, &hls, Some(&viewer), published).await;
                        expect(&app, &hls, Some(&admin), true).await;
                    }
                    expect(
                        &app,
                        &format!("{uri}.hls-v1/../master.m3u8"),
                        Some(&admin),
                        false,
                    )
                    .await;
                }
                number += 1;
            }
            asset(&db, number, "poster").await;
            let series_id = id(number);
            db.execute_unprepared(&format!("INSERT INTO series (id, name, status, is_private, published_at, poster_asset_id) VALUES ('{series_id}', 'Series', '{status}', {private}, {published_at}, '{series_id}'); INSERT INTO season (id, series_id, number) VALUES ('{series_id}', '{series_id}', 1)")).await.unwrap();
            let published = status == "published" && published_at != "NULL";
            let uri = format!("/media/{}", key(number, "poster"));
            expect(&app, &uri, None, published && !private).await;
            expect(&app, &uri, Some(&viewer), published).await;
            expect(&app, &uri, Some(&admin), true).await;
            number += 1;
            for (episode_status, episode_at) in [
                ("published", "CURRENT_TIMESTAMP"),
                ("draft", "NULL"),
                ("archived", "CURRENT_TIMESTAMP"),
                ("published", "NULL"),
            ] {
                let subtitle = number + 1;
                asset(&db, number, "video").await;
                asset(&db, subtitle, "subtitle").await;
                db.execute_unprepared(&format!("INSERT INTO episode (id, season_id, number, name, status, published_at, video_asset_id, subtitle_asset_id) VALUES ('{}', '{series_id}', {number}, 'Episode', '{episode_status}', {episode_at}, '{}', '{}')", id(number), id(number), id(subtitle))).await.unwrap();
                let visible = published && episode_status == "published" && episode_at != "NULL";
                // 同一父级与单集状态对视频和字幕执行相同的在线播放授权，下载只允许管理员。
                for (asset_number, kind) in [(number, "video"), (subtitle, "subtitle")] {
                    let path = key(asset_number, kind);
                    let uri = format!("/media/{path}");
                    expect(&app, &uri, None, visible && !private).await;
                    expect(&app, &uri, Some(&viewer), visible).await;
                    expect(&app, &uri, Some(&admin), true).await;
                    let download = format!("/media/download/{path}");
                    expect(&app, &download, Some(&viewer), false).await;
                    expect(&app, &download, Some(&admin), true).await;
                }
                number += 2;
            }
        }
    }
}

/// 验证私密剧集的 SSA 继承播放限制，且下载需要管理员会话及有效归属。
#[tokio::test]
async fn ssa_playback_and_download_follow_owner_and_session() {
    let (db, app, viewer, admin) = setup().await;
    let storage_key = "subtitle/ab/ab000000000000000000000000000001.ssa";
    let subtitle_id = id(1);
    let series_id = id(2);
    let season_id = id(3);
    let episode_id = id(4);
    db.execute_unprepared(&format!(
        "INSERT INTO media_asset (id, storage_key, original_name, mime_type, byte_size, purpose)
         VALUES ('{subtitle_id}', '{storage_key}', '字幕.ssa', 'text/x-ssa', 1, 'subtitle');
         INSERT INTO series (id, name, status, is_private, published_at)
         VALUES ('{series_id}', 'Series', 'published', true, CURRENT_TIMESTAMP);
         INSERT INTO season (id, series_id, number) VALUES ('{season_id}', '{series_id}', 1);
         INSERT INTO episode (id, season_id, number, name, status, published_at, subtitle_asset_id)
         VALUES ('{episode_id}', '{season_id}', 1, 'Episode', 'published', CURRENT_TIMESTAMP, '{subtitle_id}')"
    )).await.unwrap();
    let path = format!("/media/{storage_key}");
    let download = format!("/media/download/{storage_key}");
    expect(&app, &path, None, false).await;
    expect(&app, &path, Some(&viewer), true).await;
    expect(&app, &download, None, false).await;
    expect(&app, &download, Some(&viewer), false).await;
    let response = authorize(&app, &download, Some(&admin)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename=\"ab000000000000000000000000000001.ssa\"; filename*=UTF-8''%E5%AD%97%E5%B9%95.ssa"
    );
    db.execute_unprepared(&format!(
        "UPDATE episode SET subtitle_asset_id = NULL WHERE id = '{episode_id}'"
    ))
    .await
    .unwrap();
    expect(&app, &path, Some(&admin), false).await;
    expect(&app, &download, Some(&admin), false).await;
}

/// 验证无所有者、错误关联、不安全路径和伪造代理凭据对管理员也被拒绝。
#[tokio::test]
async fn invalid_paths_ownership_and_proxy_credentials_are_denied_even_for_admin() {
    let (db, app, viewer, admin) = setup().await;
    asset(&db, 1, "video").await;
    asset(&db, 2, "video").await;
    db.execute_unprepared(&format!("INSERT INTO movie (id, name, status, published_at, video_asset_id) VALUES ('{}', 'Public', 'published', CURRENT_TIMESTAMP, '{}')", id(1), id(1))).await.unwrap();
    let valid = format!("/media/{}", key(1, "video"));
    expect(&app, &valid, None, true).await;
    expect(&app, &format!("{valid}?download=1"), None, true).await;
    for uri in [
        format!("/media/{}", key(2, "video")),
        "/media/.incoming/file".into(),
        "/media/.quarantine/file".into(),
        valid.replace("/video/", "/poster/"),
        valid.replace("/ab/", "/aa/"),
        valid.replace("/ab/", "/ab/../ab/"),
        valid.replace("/ab/", "/ab//"),
        valid.replace("/ab/", "/%61b/"),
        valid.replace("/ab/", "/ab%2f"),
        valid.replace("/ab/", "/ab\\"),
        format!("{valid}#fragment"),
        format!("https://harbor.test{valid}"),
        format!("{valid}/extra"),
    ] {
        for cookie in [None, Some(viewer.as_str()), Some(admin.as_str())] {
            expect(&app, &uri, cookie, false).await;
        }
    }
    for headers in [
        vec![],
        vec![("x-movie-harbor-proxy-token", "wrong")],
        vec![
            ("x-movie-harbor-proxy-token", SECRET),
            ("x-movie-harbor-proxy-token", SECRET),
        ],
        vec![
            ("x-movie-harbor-proxy-token", SECRET),
            ("x-forwarded-uri", &valid),
        ],
    ] {
        let response = request(&app, &valid, Some(&admin), &headers).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.headers()["cache-control"], "private, no-store");
    }
    // 修改数据库用途和所有者后重新请求，验证管理员预览也不能绕过关联检查。
    db.execute_unprepared(&format!(
        "UPDATE media_asset SET purpose = 'poster' WHERE id = '{}'",
        id(1)
    ))
    .await
    .unwrap();
    expect(&app, &valid, Some(&admin), false).await;
    db.execute_unprepared(&format!("UPDATE media_asset SET purpose = 'video' WHERE id = '{}'; UPDATE media_asset_ownership SET owner_id = '{}' WHERE asset_id = '{}'", id(1), id(99), id(1))).await.unwrap();
    expect(&app, &valid, Some(&admin), false).await;
}

/// 验证隐私、生命周期及会话变更后的后续请求重新判断权限。
#[tokio::test]
async fn subsequent_requests_recheck_privacy_lifecycle_and_sessions() {
    let (db, app, viewer, admin) = setup().await;
    asset(&db, 1, "video").await;
    db.execute_unprepared(&format!("INSERT INTO movie (id, name, status, published_at, video_asset_id) VALUES ('{}', 'Movie', 'published', CURRENT_TIMESTAMP, '{}')", id(1), id(1))).await.unwrap();
    let uri = format!("/media/{}", key(1, "video"));
    expect(&app, &uri, None, true).await;
    db.execute_unprepared("UPDATE movie SET is_private = true")
        .await
        .unwrap();
    expect(&app, &uri, None, false).await;
    expect(&app, &uri, Some(&viewer), true).await;
    expect(&app, &uri, Some("mh_viewer_session=invalid"), false).await;
    expect(&app, &uri, Some(&format!("{viewer}; {viewer}")), false).await;
    db.execute_unprepared(
        "UPDATE viewer_session SET expires_at = CURRENT_TIMESTAMP - INTERVAL '1 second'",
    )
    .await
    .unwrap();
    expect(&app, &uri, Some(&viewer), false).await;
    db.execute_unprepared(
        "UPDATE viewer_session SET expires_at = CURRENT_TIMESTAMP + INTERVAL '1 hour'",
    )
    .await
    .unwrap();
    expect(&app, &uri, Some(&viewer), true).await;
    db.execute_unprepared("DELETE FROM viewer_user")
        .await
        .unwrap();
    expect(&app, &uri, Some(&viewer), false).await;
    expect(&app, &uri, Some(&admin), true).await;
    db.execute_unprepared(
        "UPDATE admin_session SET expires_at = CURRENT_TIMESTAMP - INTERVAL '1 second'",
    )
    .await
    .unwrap();
    expect(&app, &uri, Some(&admin), false).await;
    db.execute_unprepared("UPDATE movie SET is_private = false, status = 'archived'")
        .await
        .unwrap();
    expect(&app, &uri, None, false).await;
}

/// 验证未启用代理信任或未配置密钥时授权请求被拒绝。
#[tokio::test]
async fn authorization_requires_enabled_proxy_trust_and_a_configured_secret() {
    let (db, _, _, admin) = setup().await;
    asset(&db, 1, "video").await;
    db.execute_unprepared(&format!("INSERT INTO movie (id, name, status, published_at, video_asset_id) VALUES ('{}', 'Movie', 'published', CURRENT_TIMESTAMP, '{}')", id(1), id(1))).await.unwrap();
    for (enabled, digest) in [(false, Some(auth::csrf::digest(SECRET))), (true, None)] {
        let state = auth::AuthState {
            db: db.connection(),
            cookie_secure: true,
            origin_policy: auth::csrf::OriginPolicy::new(
                "https://harbor.test".parse().unwrap(),
                false,
            ),
            trust_proxy_headers: enabled,
            trusted_proxy_secret_digest: digest,
            mcp_api_key_digest: None,
            limits: Default::default(),
            password_work: std::sync::Arc::new(tokio::sync::Semaphore::new(2)),
        };
        let app = movie_harbor_api::media::routes::authorization_router(state);
        expect(
            &app,
            &format!("/media/{}", key(1, "video")),
            Some(&admin),
            false,
        )
        .await;
    }
}

/// 验证下载需要管理员会话，在线播放地址继续使用公开权限且不返回附件头。
#[tokio::test]
async fn movie_video_download_requires_admin_and_returns_safe_original_name() {
    let (db, app, viewer, admin) = setup().await;
    asset(&db, 1, "video").await;
    asset(&db, 2, "video").await;
    asset(&db, 3, "poster").await;
    db.execute_unprepared(&format!(
        "UPDATE media_asset SET original_name = E'海边/\r\n片段.mp4' WHERE id = '{}'; INSERT INTO movie (id, name, status, published_at, video_asset_id, poster_asset_id) VALUES ('{}', 'Public', 'published', CURRENT_TIMESTAMP, '{}', '{}')",
        id(1), id(1), id(1), id(3)
    )).await.unwrap();
    let storage_key = key(1, "video");
    let download = format!("/media/download/{storage_key}");
    expect(&app, &download, None, false).await;
    expect(&app, &download, Some(&viewer), false).await;

    let response = authorize(&app, &download, Some(&admin)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let disposition = response.headers()["content-disposition"].to_str().unwrap();
    assert!(disposition.starts_with("attachment; filename=\""));
    assert!(disposition.ends_with("filename*=UTF-8''%E6%B5%B7%E8%BE%B9_%E7%89%87%E6%AE%B5.mp4"));
    assert!(
        authorize(&app, &format!("/media/{storage_key}"), None)
            .await
            .headers()
            .get("content-disposition")
            .is_none()
    );
    for (number, purpose) in [(2, "video"), (3, "poster")] {
        expect(
            &app,
            &format!("/media/download/{}", key(number, purpose)),
            Some(&admin),
            false,
        )
        .await;
    }
}
