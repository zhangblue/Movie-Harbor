use super::{LocalMediaStorage, MEDIA_CAPACITY_RESERVE_BYTES, authorization, path};
use crate::auth::AuthState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{fs, process::Command, sync::Mutex};

const SUFFIX: &str = ".hls-v1";
const CACHE: &str = ".hls-v1";
const WORKSPACE: &str = ".hls-work";
const MASTER: &str = "master.m3u8";
const NORMALIZED_AUDIO: &str = "normalized-audio-v1";
const ORIGINAL_ONLY: &str = "original-only";

/// 仅接受由封装器生成的文件名，并将其还原为原片的受控键。
pub(super) fn original_key(resource: &str) -> Option<&str> {
    let (key, file) = resource.rsplit_once('/')?;
    let key = key.strip_suffix(SUFFIX)?;
    if media_format(key) != Some("mov") {
        return None;
    }
    let valid = file == MASTER
        || numbered(file, "stream_", ".m3u8")
        || numbered(file, "init_", ".mp4")
        || file
            .strip_prefix("segment_")
            .and_then(|name| name.split_once('_'))
            .is_some_and(|(track, segment)| digits(track) && numbered(segment, "", ".m4s"));
    valid.then_some(key)
}

/// 文件名索引只允许封装工具生成的十进制数字。
fn digits(value: &str) -> bool {
    !value.is_empty() && value.len() <= 10 && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// 校验带固定前后缀的封装产物文件名。
fn numbered(value: &str, prefix: &str, suffix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .and_then(|value| value.strip_suffix(suffix))
        .is_some_and(digits)
}

/// 从受控原片路径选择探测格式，只有 MP4 进入 HLS 封装。
fn media_format(key: &str) -> Option<&'static str> {
    path::controlled_media_url(key, "video")?;
    match key.rsplit_once('.')?.1 {
        "mp4" => Some("mov"),
        "webm" => Some("matroska"),
        "ogv" => Some("ogg"),
        _ => None,
    }
}

/// 派生副本独立存放，Caddy 只在原片授权后重写到此目录。
fn output_dir(storage: &LocalMediaStorage, key: &str) -> PathBuf {
    storage.root().join(CACHE).join(key)
}

/// 单机启动时清理专属暂存目录，完整的 HLS 目录可以跨重启复用。
pub(super) async fn recover_workspace(storage: &LocalMediaStorage) -> io::Result<()> {
    remove_directory(&storage.root().join(WORKSPACE))
}

/// 在原片删除或替换的变更锁内清理可重建副本。
pub(super) fn discard(storage: &LocalMediaStorage, key: &str) -> io::Result<()> {
    if media_format(key).is_some() {
        remove_directory(&output_dir(storage, key))?;
    }
    Ok(())
}

/// 已被清除的缓存目录按幂等成功处理。
fn remove_directory(dir: &FsPath) -> io::Result<()> {
    std::fs::remove_dir_all(dir).or_else(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error)
        }
    })
}

/// 路由与后台封装共享存储、访问校验和单任务状态。
#[derive(Clone)]
struct HlsState {
    auth: AuthState,
    storage: LocalMediaStorage,
    jobs: Arc<Mutex<Jobs>>,
}

/// 只运行一个封装任务，短暂记住失败以免轮询连续重试。
#[derive(Default)]
struct Jobs {
    active: bool,
    failed: std::collections::HashMap<String, Instant>,
}

/// 注册准备接口；清单和分段仍由 Caddy 服务。
pub(crate) fn router(auth: AuthState, storage: LocalMediaStorage) -> Router {
    Router::new()
        .route("/api/media/hls/{shard}/{file}", get(status))
        .with_state(HlsState {
            auth,
            storage,
            jobs: Default::default(),
        })
}

/// 已授权的原片按需探测或封装。支持 JSON 的播放器可以同时读取单音轨信息。
async fn status(
    State(state): State<HlsState>,
    Path((shard, file)): Path<(String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let key = format!("video/{shard}/{file}");
    let response = match media_format(&key) {
        Some(format)
            if authorization::trusted_proxy(&state.auth, &headers)
                && authorization::can_stream_video(&state.auth, &headers, &key).await =>
        {
            let wants_audio = headers
                .get(header::ACCEPT)
                .is_some_and(|value| value == "application/json");
            prepare(&state, key, format, wants_audio).await
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CACHE_CONTROL, "private, no-store")], response)
}

/// 原片元数据与 HLS 清单分别缓存，无音轨与单音轨明确区分。
#[derive(Deserialize, Serialize)]
struct OriginalAudio {
    single_audio: Option<SingleAudio>,
}

/// 控制栏展示单音轨时使用的原片标签，不包含本地路径。
#[derive(Deserialize, Serialize)]
struct SingleAudio {
    title: Option<String>,
    language: String,
}

/// 读取已有清单或音轨信息；旧版本空标记需要重新探测。
async fn prepare(
    state: &HlsState,
    key: String,
    format: &'static str,
    wants_audio: bool,
) -> Response {
    let mut jobs = state.jobs.lock().await;
    let dir = output_dir(&state.storage, &key);
    if fs::metadata(dir.join(NORMALIZED_AUDIO)).await.is_ok()
        && fs::metadata(dir.join(MASTER)).await.is_ok()
    {
        return StatusCode::OK.into_response();
    }
    if let Ok(bytes) = fs::read(dir.join(ORIGINAL_ONLY)).await
        && let Ok(info) = serde_json::from_slice::<OriginalAudio>(&bytes)
    {
        if wants_audio && info.single_audio.is_some() {
            return Json(info).into_response();
        }
        return StatusCode::NO_CONTENT.into_response();
    }
    jobs.failed
        .retain(|_, time| time.elapsed() < Duration::from_secs(60));
    if jobs.failed.contains_key(&key) {
        return StatusCode::NO_CONTENT.into_response();
    }
    if !jobs.active {
        jobs.active = true;
        let state = state.clone();
        tokio::spawn(async move {
            let result = build(&state.storage, &key, format).await;
            let mut jobs = state.jobs.lock().await;
            jobs.active = false;
            if let Err(error) = result {
                eprintln!("HLS 封装失败，继续使用原片: {error}");
                if jobs.failed.len() < 128 {
                    jobs.failed.insert(key, Instant::now());
                }
            }
        });
    }
    StatusCode::ACCEPTED.into_response()
}

/// ffprobe 返回视频和音轨的编码、索引、声道及语言。
#[derive(Deserialize)]
struct Probe {
    streams: Vec<Stream>,
}

/// 只保留映射流以及生成 HLS 所需的媒体属性。
#[derive(Deserialize)]
struct Stream {
    index: u32,
    codec_type: String,
    codec_name: Option<String>,
    channels: Option<u32>,
    tags: Option<StreamTags>,
    disposition: Option<Disposition>,
}

/// 原片标签用于单音轨展示，语言字段也用于生成 HLS。
#[derive(Deserialize)]
struct StreamTags {
    language: Option<String>,
    title: Option<String>,
    handler_name: Option<String>,
}

/// 跳过附带的封面图，并沿用原片标记的默认音轨。
#[derive(Deserialize)]
struct Disposition {
    default: u8,
    attached_pic: u8,
}

/// 保存完整产物前再次持有媒体变更锁，确保原片在制作期间未被替换或删除。
async fn build(storage: &LocalMediaStorage, key: &str, format: &'static str) -> io::Result<()> {
    if !storage.is_accessible_regular_file(key).unwrap_or(false) {
        return Err(io::Error::other("原片不可读"));
    }
    let workspace = storage.root().join(WORKSPACE);
    fs::create_dir_all(&workspace).await?;
    let staging = workspace.join(uuid::Uuid::new_v4().simple().to_string());
    fs::create_dir(&staging).await?;
    let result = async {
        package(storage, key, format, &staging).await?;
        let _guard = storage.lock_removal().await.map_err(io::Error::other)?;
        if !storage.is_accessible_regular_file(key).unwrap_or(false) {
            return Err(io::Error::other("原片已移除"));
        }
        let output = output_dir(storage, key);
        fs::create_dir_all(output.parent().expect("HLS path has a parent")).await?;
        // 已探测过的单轨文件可能还留有旧版空标记，原子替换标记以保留原始文件。
        let info = staging.join(ORIGINAL_ONLY);
        if fs::metadata(&info).await.is_ok()
            && fs::metadata(output.join(ORIGINAL_ONLY)).await.is_ok()
        {
            fs::rename(info, output.join(ORIGINAL_ONLY)).await?;
            fs::remove_dir(&staging).await
        } else if fs::metadata(output.join(MASTER)).await.is_ok() {
            replace_legacy_package(&staging, &output, &workspace).await
        } else {
            fs::rename(&staging, output).await
        }
    }
    .await;
    if result.is_err() {
        fs::remove_dir_all(&staging).await?;
    }
    result
}

/// 完整新版就绪后在媒体变更锁内替换旧副本，发布失败则恢复旧目录。
async fn replace_legacy_package(
    staging: &FsPath,
    output: &FsPath,
    workspace: &FsPath,
) -> io::Result<()> {
    let previous = workspace.join(format!("obsolete-{}", uuid::Uuid::new_v4().simple()));
    fs::rename(output, &previous).await?;
    if let Err(error) = fs::rename(staging, output).await {
        fs::rename(&previous, output).await?;
        return Err(error);
    }
    if let Err(error) = fs::remove_dir_all(previous).await {
        eprintln!("旧 HLS 副本将在下次服务启动时回收: {error}");
    }
    Ok(())
}

/// 从原片探测音轨，保留视频编码并统一 HLS 音频，避免切轨时改变解码配置。
async fn package(
    storage: &LocalMediaStorage,
    key: &str,
    format: &str,
    staging: &FsPath,
) -> io::Result<()> {
    let source = storage.root().join(key);
    let probe = tokio::time::timeout(
        Duration::from_secs(30),
        Command::new("ffprobe")
            .args(["-v", "error", "-protocol_whitelist", "file", "-f", format, "-show_entries",
                "stream=index,codec_type,codec_name,channels:stream_tags=language,title,handler_name:stream_disposition=default,attached_pic",
                "-of", "json"])
            .arg(&source).stderr(Stdio::null()).kill_on_drop(true).output(),
    ).await.map_err(io::Error::other)??;
    if !probe.status.success() {
        return Err(io::Error::other("无法探测音轨"));
    }
    let Probe { streams } = serde_json::from_slice(&probe.stdout).map_err(io::Error::other)?;
    let video = streams.iter().find(|stream| {
        stream.codec_type == "video"
            && stream
                .disposition
                .as_ref()
                .is_none_or(|value| value.attached_pic == 0)
    });
    let audio: Vec<_> = streams
        .iter()
        .filter(|stream| stream.codec_type == "audio")
        .collect();
    let Some(video) = video.filter(|video| {
        format == "mov"
            && matches!(video.codec_name.as_deref(), Some("h264" | "hevc"))
            && audio.len() > 1
    }) else {
        let single_audio = match audio.as_slice() {
            [track] => Some(SingleAudio {
                title: audio_title(track),
                language: language(track).to_owned(),
            }),
            _ => None,
        };
        let info = serde_json::to_vec(&OriginalAudio { single_audio }).map_err(io::Error::other)?;
        return fs::write(staging.join(ORIGINAL_ONLY), info).await;
    };
    let reserve = MEDIA_CAPACITY_RESERVE_BYTES;
    let estimate = fs::metadata(&source).await?.len();
    if storage.capacity()?.available_bytes < reserve.saturating_add(estimate) {
        return Err(io::Error::other("媒体卷空间不足"));
    }

    let mut command = Command::new("ffmpeg");
    command
        .current_dir(staging)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-i",
        ])
        .arg(&source)
        .args([
            "-map",
            &format!("0:{}", video.index),
            "-map_metadata",
            "-1",
            "-c",
            "copy",
        ]);
    if video.codec_name.as_deref() == Some("hevc") {
        command.args(["-tag:v", "hvc1"]);
    }
    let default = audio
        .iter()
        .position(|stream| {
            stream
                .disposition
                .as_ref()
                .is_some_and(|value| value.default != 0)
        })
        .unwrap_or(0);
    // AAC 即使声道数相同也可能使用不同的声道配置，所有备选音轨以同一编码参数生成。
    let (channels, layout, bitrate) = if audio.iter().all(|track| track.channels.unwrap_or(0) >= 6)
    {
        ("6", "5.1", "256k")
    } else {
        ("2", "stereo", "192k")
    };
    command.args([
        "-c:a",
        "aac",
        "-profile:a",
        "aac_low",
        "-ar:a",
        "48000",
        "-ac:a",
        channels,
        "-channel_layout:a",
        layout,
        "-b:a",
        bitrate,
    ]);
    let mut variants = String::from("v:0,agroup:audio");
    for (index, track) in audio.iter().enumerate() {
        command.args(["-map", &format!("0:{}", track.index)]);
        use std::fmt::Write as _;
        let flag = if index == default { "yes" } else { "no" };
        let _ = write!(
            variants,
            " a:{index},agroup:audio,default:{flag},language:{}",
            language(track)
        );
    }
    let mut child = command
        .args([
            "-f",
            "hls",
            "-hls_time",
            "6",
            "-hls_playlist_type",
            "vod",
            "-hls_segment_type",
            "fmp4",
            "-hls_fmp4_init_filename",
            "init_%v.mp4",
            "-hls_segment_filename",
            "segment_%v_%05d.m4s",
            "-var_stream_map",
            &variants,
            "-master_pl_name",
            MASTER,
            "stream_%v.m3u8",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    // 封装期间继续守住上传共用的卷预留量，并在原片消失或超时时停止。
    let deadline = Instant::now() + Duration::from_secs(3600);
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            status = child.wait() => {
                if status?.success() {
                    let master = fs::read_to_string(staging.join(MASTER)).await?;
                    if master.contains("#EXT-X-STREAM-INF:") && master.matches("#EXT-X-MEDIA:").count() == audio.len() {
                        return fs::write(staging.join(NORMALIZED_AUDIO), []).await;
                    }
                }
                return Err(io::Error::other("未生成完整的多音轨清单"));
            }
            _ = interval.tick() => {
                let usable = storage.capacity().is_ok_and(|space| space.available_bytes > reserve)
                    && storage.is_accessible_regular_file(key).unwrap_or(false);
                if Instant::now() >= deadline || !usable {
                    child.kill().await?;
                    return Err(io::Error::other("封装超时或源文件、媒体卷不可用"));
                }
            }
        }
    }
}

/// 读取用户提供的轨道名，忽略封装工具生成的通用音频处理器名称。
fn audio_title(track: &Stream) -> Option<String> {
    let tags = track.tags.as_ref()?;
    [tags.title.as_deref(), tags.handler_name.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|name| {
            !name.is_empty()
                && !["soundhandler", "audiohandler", "audio handler"]
                    .iter()
                    .any(|generic| name.eq_ignore_ascii_case(generic))
        })
        .map(|name| {
            name.chars()
                .filter(|ch| !ch.is_control())
                .take(100)
                .collect()
        })
}

/// 统一常见语言代码，其他正常标签保留，避免元数据改变封装参数结构。
fn language(track: &Stream) -> &str {
    let label = track
        .tags
        .as_ref()
        .and_then(|tags| tags.language.as_deref());
    match label {
        Some("eng") => "en",
        Some("zho" | "chi" | "cmn") => "zh",
        Some(value)
            if !value.is_empty()
                && value.len() <= 32
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') =>
        {
            value
        }
        _ => "und",
    }
}
