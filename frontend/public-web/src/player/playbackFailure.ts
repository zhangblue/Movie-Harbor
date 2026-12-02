// 播放失败时使用稳定分类和固定中文原因，避免把底层异常直接显示在页面上。
export interface PlaybackFailure {
  kind: "offline" | "network" | "server" | "unavailable" | "forbidden" | "decode" | "interrupted" | "unknown" | "session";
  message: string;
}

// 浏览器报错且尚未获得 HTTP 诊断时，把媒体错误码转换成可理解的中文说明。
export function describeMediaFailure(code: number | undefined, offline: boolean): PlaybackFailure {
  if (offline) return { kind: "offline", message: "当前网络已断开，请恢复网络后重试。" };
  if (code === 2) return { kind: "network", message: "视频加载失败，请检查网络后重试。" };
  if (code === 3 || code === 4) return { kind: "decode", message: "浏览器无法解码或不支持此视频，请尝试其他浏览器，或联系管理员检查文件。" };
  if (code === 1) return { kind: "interrupted", message: "视频加载已中断，可以重新加载视频。" };
  return { kind: "unknown", message: "暂时无法播放此视频，请重试。" };
}

// 媒体失败或用户点击重试时仅检查同源媒体响应头；不读取视频正文，也不改变服务端授权。
export async function inspectPlaybackSource(src: string, signal: AbortSignal): Promise<PlaybackFailure | null> {
  if (signal.aborted) throw new DOMException("已取消检查", "AbortError");
  let url: URL;
  try {
    url = new URL(src, window.location.href);
    if (url.origin !== window.location.origin || !url.pathname.startsWith("/media/") || url.username || url.password) throw new Error();
  } catch { return describeMediaFailure(undefined, false); }
  if (!navigator.onLine) return describeMediaFailure(undefined, true);
  const controller = new AbortController();
  // 组件切换媒体或卸载时同步取消探测，让旧请求无法继续等待。
  const cancel = () => controller.abort();
  signal.addEventListener("abort", cancel, { once: true });
  const timeout = window.setTimeout(cancel, 5000);
  try {
    const response = await fetch(url.href, { method: "HEAD", credentials: "same-origin", cache: "no-store", redirect: "error", signal: controller.signal });
    if (response.status === 200 || response.status === 206) return null;
    if (response.status === 404) return { kind: "unavailable", message: "视频不存在或暂时无法访问，请返回详情确认。" };
    if (response.status === 401 || response.status === 403) return { kind: "forbidden", message: "当前无法访问此视频，请登录后重试或返回详情确认。" };
    if (response.status >= 500) return { kind: "server", message: "视频服务暂时不可用，请稍后重试。" };
    return describeMediaFailure(undefined, false);
  } catch {
    if (signal.aborted) throw new DOMException("已取消检查", "AbortError");
    if (controller.signal.aborted) return { kind: "network", message: "视频加载超时，请检查网络后重试。" };
    return describeMediaFailure(2, !navigator.onLine);
  } finally {
    window.clearTimeout(timeout);
    signal.removeEventListener("abort", cancel);
  }
}
