use super::session;
use axum::http::{HeaderMap, Method};
use sha2::{Digest, Sha256};
use std::fmt;
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Clone)]
#[allow(clippy::large_enum_variant)] // 保持管理主体的 Admin 变体直接承载既有会话类型。
// 区分管理员会话与 MCP 凭据主体，供管理路由授权使用。
pub enum ManagementPrincipal {
    Admin(session::CurrentSession),
    Mcp { key_digest: String },
}

impl fmt::Debug for ManagementPrincipal {
    // 输出不含会话敏感信息的主体调试表示，供日志格式化时调用。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Admin(_) => f.write_str("Admin"),
            Self::Mcp { key_digest } => f
                .debug_struct("Mcp")
                .field("key_digest", key_digest)
                .finish(),
        }
    }
}

// 判断方法和路径是否在 MCP 白名单内，供管理请求授权时调用。
pub fn route_allowed(method: &Method, path: &str) -> bool {
    let Some(relative) = path.strip_prefix("/api/admin/") else {
        return false;
    };
    let segments: Vec<_> = relative.split('/').collect();
    // 在匹配含资源标识的白名单路由时验证 UUID，任一标识无效都不能放行该路径。
    let uuid = |value: &str| Uuid::parse_str(value).is_ok();
    // 删除预览与永久删除共享精确的内容层级，避免扩权到独立媒体或其他管理资源。
    let deletion_target = |parts: &[&str]| match parts {
        ["movies" | "series", id] => uuid(id),
        ["series", series, "seasons", season] => uuid(series) && uuid(season),
        ["series", series, "seasons", season, "episodes", episode] => {
            uuid(series) && uuid(season) && uuid(episode)
        }
        _ => false,
    };
    match *method {
        Method::DELETE => deletion_target(&segments),
        Method::GET => match segments.as_slice() {
            [target @ .., "delete-impact"] => deletion_target(target),
            ["contents" | "genres" | "movies" | "series"]
            | ["contents", "missing-videos"]
            | ["system", "overview"] => true,
            ["movies" | "series", id] => uuid(id),
            ["series", series, "seasons", season, "episodes", episode] => {
                uuid(series) && uuid(season) && uuid(episode)
            }
            _ => false,
        },
        Method::POST => match segments.as_slice() {
            ["genres" | "movies" | "series"] | ["media", "posters", "stage"] => true,
            ["movies" | "series", id, "publish" | "archive" | "draft"]
            | ["series", id, "seasons"] => uuid(id),
            ["series", series, "seasons", season, "episodes"] => uuid(series) && uuid(season),
            [
                "series",
                series,
                "seasons",
                season,
                "episodes",
                episode,
                "publish" | "archive" | "draft",
            ] => uuid(series) && uuid(season) && uuid(episode),
            // 字幕仅通过电影和单集上传路由接受 MCP 凭据，移除和下载仍使用管理员授权。
            ["media", "movies" | "series", id, "poster"]
            | ["media", "movies" | "episodes", id, "video" | "subtitle"] => uuid(id),
            _ => false,
        },
        // 访问范围只在电影和整剧级别修改，其他 PUT 路径继续拒绝。
        Method::PUT => match segments.as_slice() {
            ["movies" | "series", id, "privacy"] => uuid(id),
            _ => false,
        },
        Method::PATCH => match segments.as_slice() {
            ["movies" | "series", id] => uuid(id),
            // MCP 只能走季名专用路由，后台的完整季更新仍要求管理员会话。
            ["series", series, "seasons", season, "name"] => uuid(series) && uuid(season),
            ["series", series, "seasons", season, "episodes", episode] => {
                uuid(series) && uuid(season) && uuid(episode)
            }
            _ => false,
        },
        _ => false,
    }
}

// 校验 Bearer 凭据摘要并构造 MCP 主体，供管理路由认证时调用。
pub fn authenticate(headers: &HeaderMap, expected: Option<&str>) -> Option<ManagementPrincipal> {
    let expected = expected?;
    let mut values = headers.get_all(axum::http::header::AUTHORIZATION).iter();
    let header = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let (scheme, raw) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") || raw.is_empty() {
        return None;
    }
    let unpadded = raw.trim_end_matches('=');
    if unpadded.is_empty()
        || !unpadded.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/')
        })
    {
        return None;
    }

    let mut expected_bytes = [0u8; 32];
    if expected.len() != 64 {
        return None;
    }
    for (slot, pair) in expected_bytes
        .iter_mut()
        .zip(expected.as_bytes().as_chunks::<2>().0)
    {
        *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    let calculated = Sha256::digest(raw.as_bytes());
    if !bool::from(calculated.as_slice().ct_eq(&expected_bytes)) {
        return None;
    }
    Some(ManagementPrincipal::Mcp {
        key_digest: format!("{calculated:x}"),
    })
}
