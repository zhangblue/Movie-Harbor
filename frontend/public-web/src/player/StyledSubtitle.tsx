import { useEffect, useRef, useState, type RefObject } from "react";
import type JassubRenderer from "jassub";

// 字幕和字体已读取后，限制 Worker 初始化与 WASM 下载的等待时间。
const STARTUP_TIMEOUT_MS = 30_000;
const SHUTDOWN_TIMEOUT_MS = 1_000;

// 在电影和单集播放页识别后端生成的 SSA 或 ASS 地址，仅让同源受控文件进入渲染器。
export function isStyledSubtitle(url: string | null | undefined): url is string {
  return typeof url === "string" && /^\/media\/subtitle\/([a-f0-9]{2})\/\1[a-f0-9]{30}\.(?:ssa|ass)$/.test(url);
}

// 关联当前视频和全屏容器，供字幕开关与同步渲染使用。
interface StyledSubtitleProps {
  url: string;
  videoRef: RefObject<HTMLVideoElement | null>;
  stageRef: RefObject<HTMLDivElement | null>;
}

// 仅在播放带 SSA 或 ASS 的影片时加载文件、字体及 Worker，并随切集或离页释放资源。
export function StyledSubtitle({ url, videoRef, stageRef }: StyledSubtitleProps) {
  const layerRef = useRef<HTMLDivElement>(null);
  const [enabled, setEnabled] = useState(true);
  const [failed, setFailed] = useState(false);
  const [viewportFullscreen, setViewportFullscreen] = useState(false);
  const canFullscreen = document.fullscreenEnabled && typeof document.documentElement.requestFullscreen === "function";

  // 每次挂载或重开字幕时，请求当前字幕文件，并在继续前确认视频组件仍然有效。
  useEffect(() => {
    const video = videoRef.current;
    const layer = layerRef.current;
    if (!enabled || !video || !layer) return;

    const request = new AbortController();
    const canvas = document.createElement("canvas");
    let renderer: JassubRenderer | undefined;
    let ready = false;
    let startupTimer: number | undefined;

    // 浏览器未收到 Worker 就绪消息时，停止悬挂请求并单独提示字幕不可用。
    function reportFailure() {
      if (!request.signal.aborted) setFailed(true);
      request.abort();
      dispose();
    }

    // 关闭字幕、切集或加载失败时释放画布和后台 Worker，避免旧字幕残留。
    function dispose() {
      window.clearTimeout(startupTimer);
      canvas.remove();
      const active = renderer;
      renderer = undefined;
      if (!active) return;
      // 固定版本的 destroy 会先等待 Worker。未就绪时直接终止，已就绪时允许清理后再兜底。
      active._worker.removeEventListener("error", reportFailure);
      active._worker.removeEventListener("messageerror", reportFailure);
      if (!ready) {
        active._worker.terminate();
        void active.destroy().catch(() => {});
        return;
      }
      const shutdownTimer = window.setTimeout(() => active._worker.terminate(), SHUTDOWN_TIMEOUT_MS);
      void active.destroy().catch(() => {}).finally(() => window.clearTimeout(shutdownTimer));
    }

    // 从本站读取字幕和回退字体，统一把响应失败交给字幕提示。
    async function loadAsset(path: string) {
      const response = await fetch(path, { credentials: "same-origin", mode: "same-origin", signal: request.signal });
      if (!response.ok) throw new Error("无法读取字幕资源");
      return response;
    }

    // 先由页面获取字幕以可靠处理未授权和不存在的响应，再启动渲染器。
    async function attach(video: HTMLVideoElement, layer: HTMLDivElement) {
      const [{ default: JASSUB }, { default: font }, response] = await Promise.all([
        import("jassub"),
        import("./fonts/NotoSansSC-Regular.woff2?url"),
        loadAsset(url),
      ]);
      const [subContent, fontBytes] = await Promise.all([
        response.text(),
        loadAsset(font).then((fontResponse) => fontResponse.arrayBuffer()),
      ]);
      if (request.signal.aborted) return;
      // 静态站的路由回退可能以 200 提供 HTML，只有 WOFF2 内容才交给 libass。
      if (new TextDecoder().decode(fontBytes.slice(0, 4)) !== "wOF2") {
        throw new Error("字幕回退字体格式无效");
      }

      // 等待 Worker 就绪后才绑定视频，可捕获初始化和轨道读取失败。
      layer.append(canvas);
      const active = new JASSUB({
        canvas,
        subContent,
        defaultFont: "noto sans sc",
        fonts: [new Uint8Array(fontBytes)],
        queryFonts: false,
      });
      renderer = active;
      active._worker.addEventListener("error", reportFailure);
      active._worker.addEventListener("messageerror", reportFailure);
      startupTimer = window.setTimeout(reportFailure, STARTUP_TIMEOUT_MS);
      await active.ready;
      if (request.signal.aborted) return;
      ready = true;
      await active.setVideo(video);
      window.clearTimeout(startupTimer);
    }

    void attach(video, layer).catch(reportFailure);

    return () => {
      request.abort();
      dispose();
    };
  }, [enabled, url, videoRef]);

  // 原生容器全屏不可用时，用网页全屏展示视频及字幕，退出或切集时撤销样式。
  useEffect(() => {
    const stage = stageRef.current;
    if (!viewportFullscreen || !stage) return;
    stage.classList.add("ssa-viewport-fullscreen");
    // 网页全屏没有浏览器内置的退出操作，使用与原生全屏一致的 Escape。
    function exitOnEscape(event: KeyboardEvent) {
      if (event.key === "Escape") setViewportFullscreen(false);
    }
    document.addEventListener("keydown", exitOnEscape);
    return () => {
      stage.classList.remove("ssa-viewport-fullscreen");
      document.removeEventListener("keydown", exitOnEscape);
    };
  }, [stageRef, viewportFullscreen]);

  // 切换字幕时清除旧错误，使观众可以重新尝试读取字幕。
  function toggleSubtitles() {
    setFailed(false);
    setEnabled((current) => !current);
  }

  // 将视频和字幕画布一起全屏，保证叠加字幕与视频处于同一个全屏元素。
  function toggleFullscreen() {
    const stage = stageRef.current;
    if (!stage) return;
    if (viewportFullscreen || !canFullscreen) {
      setViewportFullscreen(!viewportFullscreen);
    } else if (document.fullscreenElement === stage) {
      void document.exitFullscreen().catch(() => {});
    } else {
      void stage.requestFullscreen().catch(() => setViewportFullscreen(true));
    }
  }

  return <>
    <div className="ssa-overlay" ref={layerRef} aria-hidden="true" />
    <div className="ssa-controls">
      <button className="pill" type="button" aria-pressed={enabled} onClick={toggleSubtitles}>
        {enabled ? "隐藏字幕" : "显示字幕"}
      </button>
      <button className="pill" type="button" onClick={toggleFullscreen}>{viewportFullscreen ? "退出全屏" : "切换全屏"}</button>
      {failed && <p role="status">字幕加载失败，视频仍可播放。</p>}
    </div>
  </>;
}
