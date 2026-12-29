import Artplayer from "artplayer";
import type Hls from "hls.js";

// Safari 的原生音轨 API 尚未纳入 TypeScript 的通用 DOM 声明。
interface NativeAudioTrack { enabled: boolean; language: string; label: string }
interface NativeAudioTracks extends EventTarget, ArrayLike<NativeAudioTrack> {}

// 两种播放引擎均使用原有索引，避免同语言的音轨被合并。
interface TrackChoice { label: string; selected: boolean; select: () => void }

// 允许现有播放器在 HLS 失败时复用同一视频元素，并释放切集所用的资源。
export interface ArtPlayback { fallback: () => boolean; destroy: () => void }

// 从受控原片地址推导同源探测入口，只有 MP4 可接入 HLS。
export function hlsPaths(src: string) {
  const match = /^\/media\/video\/([a-f0-9]{2})\/(\1[a-f0-9]{30}\.(mp4|webm|ogv))$/.exec(src);
  if (!match) return null;
  const key = `${match[1]}/${match[2]}`;
  return { status: `/api/media/hls/${key}`, master: match[3] === "mp4" ? `/media/video/${key}.hls-v1/master.m3u8` : undefined };
}

// 播放器依据文件元数据展示语言，未知语言回退到轨道序号。
function audioLanguageLabel(language: string) {
  const code = language.toLowerCase().split("-")[0];
  return /^(zh|zho|chi|cmn)$/.test(code) ? "中文"
    : /^(en|eng)$/.test(code) ? "英语"
    : /^[a-z]{2,3}$/.test(code) && code !== "und" && typeof Intl.DisplayNames === "function"
      ? new Intl.DisplayNames(["zh-CN"], { type: "language", fallback: "none" }).of(code)
    : undefined;
}

// 多音轨菜单保留序号，确保同语言的音轨仍可区分。
export function audioTrackLabel(language: string, index: number) {
  const known = audioLanguageLabel(language);
  const number = `音轨 ${index + 1}`;
  return known ? `${known} · ${number}` : number;
}

// 单轨按原片名称、语言、序号依次回退。
function singleTrackLabel(title: string | null, language: string) {
  const name = title?.trim() || audioLanguageLabel(language);
  return name ? `音轨 · ${name}` : "音轨 1";
}

// 创建播放器控制栏按钮，并保持触摸区域、键盘焦点和展开状态一致。
function controlButton(label: string) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "mh-art-control-button";
  button.textContent = label;
  return button;
}

// 供原生 HLS 与 hls.js 共用的控制栏音轨菜单。
function audioControl() {
  const control = document.createElement("div");
  control.className = "mh-audio-control";
  control.hidden = true;
  const toggle = controlButton("音轨");
  const single = document.createElement("span");
  single.className = "mh-single-audio";
  single.hidden = true;
  const menu = document.createElement("div");
  menu.className = "mh-audio-menu";
  menu.setAttribute("role", "group");
  menu.setAttribute("aria-label", "选择音轨");
  control.append(toggle, single, menu);

  // 打开菜单时阻止底栏自动隐藏，关闭时恢复播放器原有行为。
  function open(visible: boolean) {
    menu.hidden = !visible;
    toggle.setAttribute("aria-expanded", String(visible));
    control.closest(".art-video-player")?.classList.toggle("mh-audio-open", visible);
  }
  open(false);
  toggle.addEventListener("click", () => open(Boolean(menu.hidden)));
  control.addEventListener("keydown", event => {
    if (event.key === "Escape" && !menu.hidden) {
      event.stopPropagation();
      open(false);
      toggle.focus();
    }
  });
  // 点播放器外部时收起菜单，切集时与播放器一起取消监听。
  function closeOutside(event: PointerEvent) {
    if (!menu.hidden && event.target instanceof Node && !control.contains(event.target)) open(false);
  }
  document.addEventListener("pointerdown", closeOutside);

  return {
    control,
    // 实际播放引擎确认后才更新选中轨道。
    update(choices: TrackChoice[], singleLabel?: string) {
      const canChoose = choices.length > 1;
      control.hidden = !canChoose && !singleLabel;
      single.hidden = canChoose || !singleLabel;
      single.textContent = singleLabel ?? "";
      single.title = singleLabel ?? "";
      toggle.hidden = !canChoose;
      if (!canChoose) open(false);
      const selected = choices.find(track => track.selected);
      toggle.title = selected?.label ?? "选择音轨";
      toggle.setAttribute("aria-label", selected ? `音轨，当前${selected.label}` : "选择音轨");
      menu.replaceChildren(...choices.map(track => {
        const button = controlButton(track.label);
        button.setAttribute("aria-pressed", String(track.selected));
        button.addEventListener("click", () => {
          track.select();
          open(false);
          toggle.focus();
        });
        return button;
      }));
    },
    // 保证单页导航不会残留文档监听器。
    destroy() { document.removeEventListener("pointerdown", closeOutside); },
  };
}

// 用户通过 Artplayer 控制栏切换 WebVTT，浏览器仍负责实际绘制字幕。
function vttControl(track: HTMLTrackElement) {
  const button = controlButton("字幕");
  button.setAttribute("aria-pressed", "true");
  button.addEventListener("click", () => {
    const enabled = track.track.mode !== "showing";
    track.track.mode = enabled ? "showing" : "hidden";
    button.setAttribute("aria-pressed", String(enabled));
  });
  return button;
}

// 装配正式播放器，同时保持页面已有的 HTMLVideoElement 和 React 媒体事件。
export function mountArtPlayback(
  container: HTMLDivElement, video: HTMLVideoElement, src: string, styled: boolean,
  beforeSwap: () => void,
): ArtPlayback {
  const origin = video.parentElement!;
  const audio = audioControl();
  const request = new AbortController();
  const native = (video as HTMLVideoElement & { audioTracks?: NativeAudioTracks }).audioTracks;
  const supportsNative = Boolean(native && video.canPlayType("application/vnd.apple.mpegurl"));
  let engine: Hls | undefined;
  let usingHls = false;
  let readyMaster: string | undefined;
  let timer: number | undefined;
  let switchedIndex = -1;
  let originalAudioLabel: string | undefined;
  const vtt = video.querySelector("track");

  // 播放器换源和断线恢复由播放页负责，销毁界面时先把 React 的节点放回原父级。
  Artplayer.REMOVE_SRC_WHEN_DESTROY = false;
  const art = new Artplayer({
    container, url: src, proxy: () => video,
    lang: "zh-cn", theme: "var(--mh-color-accent)", playsInline: true,
    autoplay: false, autoPlayback: false, hotkey: false,
    fullscreen: !styled, fullscreenWeb: !styled, pip: !styled,
    moreVideoAttr: { preload: "metadata" },
    controls: [
      { name: "mh-audio", position: "right", index: 10, html: audio.control },
      ...(vtt ? [{ name: "mh-vtt", position: "right" as const, index: 9, html: vttControl(vtt) }] : []),
    ],
  });
  // 避免 Artplayer 的自动重新加载绕过现有会话复核和进度恢复。
  art.off("video:error");

  // 使用 Safari 报告的选中状态更新原生媒体的菜单。
  function refreshNative() {
    if (engine) return;
    const tracks = Array.from(native ?? []);
    const track = tracks[0];
    const singleLabel = originalAudioLabel ?? (tracks.length === 1 ? singleTrackLabel(track.label, track.language) : undefined);
    audio.update(tracks.map((track, index) => ({
      label: audioTrackLabel(track.language, index),
      selected: track.enabled,
      // 切换时仅更新音轨，不修改播放位置。
      select() {
        for (const candidate of Array.from(native ?? [])) candidate.enabled = candidate === track;
        refreshNative();
      },
    })), singleLabel);
  }

  // 把 hls.js 的索引交还给引擎，等对应事件确认音频切换。
  function refreshEngine() {
    const active = engine;
    if (!active) return;
    audio.update(active.audioTracks.map((track, index) => ({
      label: audioTrackLabel(track.lang ?? "", index),
      selected: (switchedIndex < 0 ? active.audioTrack : switchedIndex) === index,
      select() { active.audioTrack = index; },
    })));
  }

  // 浏览器无法播放 HLS 时回到同一份原片，保留最后有效位置和授权诊断。
  function fallback() {
    if (!usingHls) return false;
    beforeSwap();
    usingHls = false;
    const active = engine;
    engine = undefined;
    active?.destroy();
    audio.update([]);
    video.src = src;
    return true;
  }

  // HLS 只在暂停时接管，避免后台封装完成导致正在观看的视频中断。
  async function activate() {
    if (!readyMaster || !video.paused || video.ended || usingHls || request.signal.aborted) return;
    const master = readyMaster;
    if (supportsNative) {
      readyMaster = undefined;
      beforeSwap();
      usingHls = true;
      video.src = master;
      return;
    }
    const { default: HlsEngine } = await import("hls.js");
    if (request.signal.aborted || usingHls || readyMaster !== master || !video.paused || video.ended) return;
    readyMaster = undefined;
    if (!HlsEngine.isSupported()) return;
    beforeSwap();
    usingHls = true;
    const active = new HlsEngine();
    engine = active;
    active.on(HlsEngine.Events.AUDIO_TRACKS_UPDATED, refreshEngine);
    active.on(HlsEngine.Events.AUDIO_TRACK_SWITCHED, (_event, data) => {
      switchedIndex = active.audioTracks.findIndex(track => track.id === data.id);
      refreshEngine();
    });
    active.on(HlsEngine.Events.ERROR, (_event, data) => { if (data.fatal) fallback(); });
    active.loadSource(master);
    active.attachMedia(video);
  }

  // 暂停或页面第一次取得清单时尝试接入，加载 HLS 模块失败时继续使用原片。
  function activateWhenPaused() { void activate().catch(() => { fallback(); }); }

  // 已授权的原片按需准备封装；离页或切集后不再轮询服务。
  async function check(paths: NonNullable<ReturnType<typeof hlsPaths>>, deadline: number) {
    if (request.signal.aborted || Date.now() >= deadline) return;
    try {
      const response = await fetch(paths.status, {
        signal: request.signal, credentials: "same-origin", cache: "no-store",
        headers: { Accept: "application/json" },
      });
      if (request.signal.aborted) return;
      if (response.status === 200) {
        if (response.headers.get("content-type")?.startsWith("application/json")) {
          const info: { single_audio?: { title: string | null; language: string } } = await response.json();
          if (!request.signal.aborted && info.single_audio) {
            originalAudioLabel = singleTrackLabel(info.single_audio.title, info.single_audio.language);
            refreshNative();
          }
        } else {
          readyMaster = paths.master;
          activateWhenPaused();
        }
      } else if (response.status === 202) {
        timer = window.setTimeout(() => { void check(paths, deadline); }, 3_000);
      }
    } catch { /* 探测失败不阻断原片与它自己的播放诊断。 */ }
  }

  const trackEvents = ["addtrack", "removetrack", "change"];
  for (const event of trackEvents) native?.addEventListener?.(event, refreshNative);
  video.addEventListener("loadedmetadata", refreshNative);
  video.addEventListener("pause", activateWhenPaused);
  const paths = hlsPaths(src);
  if (paths) void check(paths, Date.now() + 3_600_000);
  return {
    fallback,
    // 在切集和卸载时销毁两个播放引擎及其后台监听。
    destroy() {
      request.abort();
      window.clearTimeout(timer);
      for (const event of trackEvents) native?.removeEventListener?.(event, refreshNative);
      video.removeEventListener("loadedmetadata", refreshNative);
      video.removeEventListener("pause", activateWhenPaused);
      audio.destroy();
      engine?.destroy();
      origin.append(video);
      art.destroy();
    },
  };
}
