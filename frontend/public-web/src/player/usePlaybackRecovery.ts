import { useEffect, useRef, useState, type RefObject } from "react";
import { describeMediaFailure, inspectPlaybackSource, type PlaybackFailure } from "./playbackFailure";

// 单一判别状态描述播放反馈，避免错误、缓冲和恢复提示同时出现。
type PlaybackState = { phase: "loading" | "ready" | "diagnosing" | "retrying" | "reloading" | "restored" }
  | { phase: "buffering"; slow: boolean }
  | { phase: "error"; failure: PlaybackFailure };

// 由共用播放器调用，管理媒体诊断、手动重载、缓冲反馈与异步请求生命周期。
export function usePlaybackRecovery(src: string, videoRef: RefObject<HTMLVideoElement | null>, authenticated: boolean, validate: () => Promise<boolean>) {
  const [state, setState] = useState<PlaybackState>({ phase: "loading" });
  const current = useRef(state);
  const alive = useRef(true);
  const generation = useRef(0);
  const pending = useRef<AbortController | null>(null);
  const shortTimer = useRef<number | undefined>(undefined);
  const longTimer = useRef<number | undefined>(undefined);
  // 故障和重载期间立即阻止归零事件保存进度，不等待 React 下一轮渲染。
  const blocksProgress = useRef(false);

  // 媒体事件和异步诊断完成时同步可见状态与事件处理器使用的当前阶段。
  function update(next: PlaybackState) { if (alive.current) { current.current = next; setState(next); } }
  // 播放恢复、开始诊断或卸载时清除全部缓冲计时器。
  function clearWaiting() {
    window.clearTimeout(shortTimer.current); window.clearTimeout(longTimer.current);
    shortTimer.current = undefined; longTimer.current = undefined;
  }
  // 当前工作失效时取消网络并推进代次，迟到响应即使未遵守取消也不能更新状态。
  function cancelProbe() { generation.current += 1; pending.current?.abort(); pending.current = null; }
  // 加载或缓冲等待时延迟显示提示，长等待仅提供人工恢复而不自动循环请求。
  function waiting() {
    if (["error", "diagnosing", "retrying", "reloading"].includes(current.current.phase) || longTimer.current !== undefined) return;
    if (!navigator.onLine) { fail(2); return; }
    shortTimer.current = window.setTimeout(() => update({ phase: "buffering", slow: false }), 800);
    longTimer.current = window.setTimeout(() => update({ phase: "buffering", slow: true }), 15000);
  }
  // 每次错误和重试先校验已有普通用户会话，再检查媒体；所有步骤均受当前代次约束。
  async function check(controller: AbortController, version: number): Promise<PlaybackFailure | null | undefined> {
    // 会话请求和 HEAD 共用有界检查窗口；共享会话请求不能取消时也停止等待其迟到结果。
    let rejectCancellation!: (error: DOMException) => void;
    const cancelled = new Promise<never>((_resolve, reject) => { rejectCancellation = reject; });
    // 任何取消都释放本次等待，最终由代次判断是丢弃旧工作还是报告当前检查超时。
    const abort = () => rejectCancellation(new DOMException("检查已结束", "AbortError"));
    controller.signal.addEventListener("abort", abort, { once: true });
    const timeout = window.setTimeout(() => controller.abort(), 5000);
    // 将会话及媒体检查串行组合，确认身份后才允许发送媒体探测。
    async function inspect(): Promise<PlaybackFailure | null | undefined> {
      if (authenticated && !(await validate())) {
        if (alive.current && version === generation.current) return { kind: "session", message: "登录已失效，请重新登录后再播放。" };
        return undefined;
      }
      if (!alive.current || version !== generation.current || controller.signal.aborted) return undefined;
      return inspectPlaybackSource(src, controller.signal);
    }
    try {
      const failure = await Promise.race([inspect(), cancelled]);
      return alive.current && version === generation.current ? failure : undefined;
    } catch {
      if (!alive.current || version !== generation.current) return undefined;
      if (controller.signal.aborted) return { kind: "network", message: "视频检查超时，请检查网络后重试。" };
      return describeMediaFailure(2, !navigator.onLine);
    } finally {
      window.clearTimeout(timeout); controller.signal.removeEventListener("abort", abort);
    }
  }
  // 收到真正的媒体错误后只开启一个诊断，并把安全的中文原因留在页面上。
  function fail(code?: number) {
    if (pending.current) return;
    clearWaiting(); cancelProbe(); blocksProgress.current = true;
    const controller = new AbortController(); pending.current = controller;
    const version = generation.current;
    update({ phase: "diagnosing" });
    // HEAD 原因优先于浏览器线索，避免把授权拒绝或服务器故障误报为格式不支持。
    void check(controller, version).then(failure => {
      if (failure === undefined || !alive.current || version !== generation.current) return;
      pending.current = null;
      update({ phase: "error", failure: failure ?? describeMediaFailure(code, !navigator.onLine) });
    });
  }
  // 用户明确点击后复核权限与可读性，成功才重载媒体；失败保留原进度及中文原因。
  function retry(beforeLoad: () => void, load = () => videoRef.current?.load()) {
    if (pending.current || current.current.phase === "reloading") return;
    clearWaiting(); cancelProbe(); blocksProgress.current = true;
    const controller = new AbortController(); pending.current = controller;
    const version = generation.current;
    update({ phase: "retrying" });
    void check(controller, version).then(failure => {
      if (failure === undefined || !alive.current || version !== generation.current) return;
      pending.current = null;
      if (failure) { update({ phase: "error", failure }); return; }
      // 先保护恢复位置再调用 load，避免同步触发的暂停事件将旧位置写成零。
      beforeLoad(); update({ phase: "reloading" });
      // 浏览器迟迟不给元数据也要提供出口，保留位置并重新启用手动重试。
      longTimer.current = window.setTimeout(() => update({ phase: "error", failure: { kind: "network", message: "视频重新加载超时，请重试。" } }), 15000);
      try { load(); }
      catch { clearWaiting(); update({ phase: "error", failure: describeMediaFailure(undefined, false) }); }
    });
  }
  // 元数据恢复位置后解除进度锁，保留等待用户点击播放的明确中文提示。
  function restored() { clearWaiting(); blocksProgress.current = false; update({ phase: "restored" }); }
  // 自行恢复或真正播放时取消旧诊断；重载尚未恢复位置时不提前解除进度锁。
  function ready(playing = false) {
    if (current.current.phase === "reloading") return;
    clearWaiting(); cancelProbe(); blocksProgress.current = false;
    if (!playing && current.current.phase === "restored") return;
    update({ phase: "ready" });
  }

  useEffect(() => {
    alive.current = true;
    // 首次加载也有长等待出口，防止没有 error 事件时永远停留在加载提示。
    longTimer.current = window.setTimeout(() => update({ phase: "buffering", slow: true }), 15000);
    // 网络事件只更新当前失败提示；有缓存仍在播放的媒体不强制暂停。
    const offline = () => { if (current.current.phase !== "ready" && current.current.phase !== "restored") { cancelProbe(); clearWaiting(); blocksProgress.current = true; update({ phase: "error", failure: describeMediaFailure(2, true) }); } };
    // 网络恢复后仍由用户决定重载，不自动开始视频或发出声音。
    const online = () => { if (current.current.phase === "error" && current.current.failure.kind === "offline") update({ phase: "error", failure: { kind: "network", message: "网络已恢复，请重新加载视频。" } }); };
    window.addEventListener("offline", offline); window.addEventListener("online", online);
    return () => { alive.current = false; cancelProbe(); clearWaiting(); window.removeEventListener("offline", offline); window.removeEventListener("online", online); };
  }, [src]);

  const busy = state.phase === "retrying" || state.phase === "reloading";
  const canRetry = state.phase === "error" || (state.phase === "buffering" && state.slow) || busy;
  let message: string;
  if (state.phase === "error") message = state.failure.message;
  else if (state.phase === "diagnosing") message = "正在检查播放问题…";
  else if (state.phase === "retrying") message = "正在检查视频是否可以重新加载…";
  else if (state.phase === "reloading") message = "正在重新加载视频并恢复播放位置…";
  else if (state.phase === "restored") message = "视频已重新加载，点击播放继续。";
  else if (state.phase === "buffering") message = state.slow ? "视频加载较慢，可以继续等待或重试。" : "正在缓冲，请稍候…";
  else message = state.phase === "ready" ? "视频已可以播放" : "正在加载视频…";
  return { message, error: state.phase === "error", busy, canRetry, blocksProgress, fail, retry, waiting, ready, restored };
}
