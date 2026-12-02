import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ViewerContext } from "../auth/ViewerContext";
import { VideoPlayer } from "./VideoPlayer";
import { completeProgress, getProgress, saveProgress } from "./progressStore";

// 媒体替身只替换浏览器边界；播放器、探测、状态和进度逻辑仍真实运行。
beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  vi.spyOn(HTMLMediaElement.prototype, "load").mockImplementation(() => {});
  vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
  vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null, { status: 200 })));
  localStorage.clear();
});
// 先卸载触发真实清理，再还原网络和计时器，避免未完成的恢复污染后续用例。
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); localStorage.clear(); });

// 测试中为浏览器媒体元素提供有效的播放位置和时长。
function position(video: HTMLVideoElement, time: number, duration = 600) {
  Object.defineProperty(video, "duration", { configurable: true, value: duration }); video.currentTime = time;
}
// 触发浏览器媒体错误；真实错误字符串不应成为页面文案。
function fail(video: HTMLVideoElement, code = 2) {
  Object.defineProperty(video, "error", { configurable: true, value: { code, message: "private diagnostic" } }); fireEvent.error(video);
}
// 每个恢复用例使用明确内容键，避免错误操作触碰其他影片的进度。
function mountPlayer() {
  return render(<VideoPlayer contentKey="movie:one" src="/media/one.mp4" title="播放测试影片" />);
}

// 正常播放不发探测，失败原因和恢复入口才按需呈现。
it("shows Chinese loading and readiness without probing a healthy video", () => {
  mountPlayer();
  expect(screen.getByRole("status")).toHaveTextContent("正在加载视频");
  fireEvent.canPlay(screen.getByTestId<HTMLVideoElement>("native-video"));
  expect(screen.getByRole("status")).toHaveTextContent("视频已可以播放");
  expect(fetch).not.toHaveBeenCalled();
});

// 相同浏览器错误可能来自网络或权限，页面必须优先呈现 HEAD 确认的中文原因。
it.each([[404, "视频不存在或暂时无法访问"], [503, "视频服务暂时不可用"], [403, "当前无法访问"]])(
  "renders a Chinese failure reason and retry action for HTTP %s", async (status, reason) => {
    vi.mocked(fetch).mockResolvedValue(new Response(null, { status: Number(status) }));
    mountPlayer(); fail(screen.getByTestId<HTMLVideoElement>("native-video"), 4);
    expect(await screen.findByRole("alert")).toHaveTextContent(String(reason));
    expect(screen.getByRole("button", { name: "重新加载视频" })).toBeEnabled();
    expect(screen.getByRole("alert")).not.toHaveTextContent("private diagnostic");
  },
);

// HTTP 可读时才把解码线索用于提示，不把网络问题一律说成格式不支持。
it.each([[2, "检查网络"], [3, "无法解码或不支持"], [4, "无法解码或不支持"], [1, "已中断"]])(
  "explains media error code %s in Chinese", async (code, reason) => {
    mountPlayer(); fail(screen.getByTestId<HTMLVideoElement>("native-video"), Number(code));
    expect(await screen.findByRole("alert")).toHaveTextContent(String(reason));
  },
);

// 短暂 waiting 不闪烁，持续等待才提示缓冲和人工重载，恢复事件清理旧计时器。
it("delays buffering by 800ms, offers retry after 15s, and clears timers on recovery", () => {
  mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video"); fireEvent.canPlay(video); fireEvent.waiting(video);
  act(() => vi.advanceTimersByTime(799)); expect(screen.queryByText(/正在缓冲/)).toBeNull();
  act(() => vi.advanceTimersByTime(1)); expect(screen.getByRole("status")).toHaveTextContent("正在缓冲");
  act(() => vi.advanceTimersByTime(14200)); expect(screen.getByRole("status")).toHaveTextContent("视频加载较慢");
  expect(screen.getByRole("button", { name: "重新加载视频" })).toBeEnabled();
  fireEvent.playing(video); act(() => vi.advanceTimersByTime(20000));
  expect(screen.getByRole("status")).toHaveTextContent("视频已可以播放");
  expect(screen.queryByRole("button", { name: "重新加载视频" })).toBeNull();
});

// 错误诊断只允许一个在途请求，自行恢复后的迟到失败不能盖住可播放状态。
it("deduplicates diagnosis and ignores its late result after canplay", async () => {
  let resolve!: (response: Response) => void;
  vi.mocked(fetch).mockImplementation(() => new Promise(done => { resolve = done; }));
  mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video"); fail(video); fail(video);
  expect(fetch).toHaveBeenCalledOnce();
  fireEvent.canPlay(video);
  await act(async () => { resolve(new Response(null, { status: 404 })); });
  expect(screen.getByRole("status")).toHaveTextContent("视频已可以播放"); expect(screen.queryByRole("alert")).toBeNull();
});

// 手动重载保留故障前位置，load 触发的暂停与归零不能覆盖记录，也不能自动恢复声音。
it("restores position after manual reload without persisting a reset zero or autoplaying", async () => {
  const view = mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video");
  position(video, 180); fireEvent.timeUpdate(video); fail(video); await screen.findByRole("alert");
  expect(getProgress("movie:one")?.position).toBe(180);
  fireEvent.click(screen.getByRole("button", { name: "重新加载视频" }));
  await act(async () => {});
  expect(video.load).toHaveBeenCalledOnce();
  position(video, 0); fireEvent.pause(video); fireEvent.timeUpdate(video);
  expect(getProgress("movie:one")?.position).toBe(180);
  fireEvent.loadedMetadata(video); expect(video.currentTime).toBe(180);
  expect(video.play).not.toHaveBeenCalled();
  expect(screen.getByRole("status")).toHaveTextContent("点击播放");
  view.unmount(); expect(getProgress("movie:one")?.position).toBe(180);
});

// 用户还未选续播方式时，重载不能擅自选继续或清除旧进度。
it("keeps the pending resume choice through errors and manual reload", async () => {
  saveProgress("movie:one", 130, 600); mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video");
  fail(video); await screen.findByRole("alert"); fireEvent.click(screen.getByRole("button", { name: "重新加载视频" }));
  await act(async () => {}); position(video, 0); fireEvent.loadedMetadata(video);
  expect(video.controls).toBe(false); expect(screen.getByRole("button", { name: "继续播放" })).toBeInTheDocument();
  expect(getProgress("movie:one")?.position).toBe(130);
  fireEvent.click(screen.getByRole("button", { name: "继续播放" }));
  Object.defineProperty(video, "readyState", { configurable: true, value: 1 }); fireEvent.loadedMetadata(video);
  expect(video.currentTime).toBe(130);
});

// 即使元数据改变，恢复位置也只能落在当前视频有效时长内。
it("clamps the restored position to the reloaded duration", async () => {
  mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video"); position(video, 180); fail(video);
  await screen.findByRole("alert"); fireEvent.click(screen.getByRole("button", { name: "重新加载视频" }));
  await act(async () => {}); position(video, 0, 100); fireEvent.loadedMetadata(video); expect(video.currentTime).toBe(100);
});

// 已完成记录只有真正再次播放才可改写；重载、暂停与离页都不应取消完成状态。
it("preserves completed progress when merely reloading", async () => {
  completeProgress("movie:one", 600, 600); mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video");
  fail(video); await screen.findByRole("alert"); fireEvent.click(screen.getByRole("button", { name: "重新加载视频" }));
  await act(async () => {}); position(video, 0); fireEvent.loadedMetadata(video); fireEvent.pause(video);
  expect(getProgress("movie:one")?.completed).toBe(true);
});

// 相同错误中的重复点击不重复发起重载，待前一轮检查结束才允许后续操作。
it("disables repeated retries while a probe is pending and cancels on unmount", async () => {
  const view = mountPlayer(); fail(screen.getByTestId<HTMLVideoElement>("native-video")); await screen.findByRole("alert");
  let requestSignal: AbortSignal | null | undefined;
  vi.mocked(fetch).mockImplementation((_url, init) => { requestSignal = init?.signal; return new Promise(() => {}); });
  fireEvent.click(screen.getByRole("button", { name: "重新加载视频" }));
  fireEvent.click(screen.getByRole("button", { name: "重新加载视频" }));
  expect(screen.getByRole("button", { name: "重新加载视频" })).toBeDisabled();
  expect(fetch).toHaveBeenCalledTimes(2); view.unmount(); expect(requestSignal?.aborted).toBe(true);
});

// 网络恢复只提示用户重试，不暗中加载或播放。
it("explains offline failures and waits for a manual retry after reconnecting", async () => {
  const online = vi.spyOn(navigator, "onLine", "get").mockReturnValue(false);
  mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video"); fail(video);
  expect(await screen.findByRole("alert")).toHaveTextContent("网络已断开");
  online.mockReturnValue(true); fireEvent(window, new Event("online"));
  expect(screen.getByRole("alert")).toHaveTextContent("网络已恢复"); expect(video.load).not.toHaveBeenCalled(); expect(video.play).not.toHaveBeenCalled();
});

// 已确认失效的普通用户会话必须阻止重载；不尝试拿管理员权限补救。
it("uses session validation before a protected retry and explains expiry in Chinese", async () => {
  const validate = vi.fn().mockResolvedValue(false);
  render(<ViewerContext.Provider value={{ revision: 0, authenticated: true, viewerId: "viewer", discoveryPending: false,
    validate, expire: vi.fn(), recordScope: vi.fn(), syncProgress: vi.fn().mockResolvedValue(false), progressReady: true }}>
    <VideoPlayer contentKey="movie:one" src="/media/one.mp4" viewerId="viewer" title="私密影片" />
  </ViewerContext.Provider>);
  const video = screen.getByTestId<HTMLVideoElement>("native-video"); fail(video);
  expect(await screen.findByRole("alert")).toHaveTextContent("登录已失效");
  expect(fetch).not.toHaveBeenCalled(); expect(video.load).not.toHaveBeenCalled();
});

// 切换单集或账号时旧探测立即取消，即使网络替身迟到仍不能污染新播放器。
it("isolates late failures from a different episode and viewer", async () => {
  let resolve!: (response: Response) => void;
  vi.mocked(fetch).mockImplementation(() => new Promise(done => { resolve = done; }));
  const view = mountPlayer(); fail(screen.getByTestId<HTMLVideoElement>("native-video"));
  view.rerender(<VideoPlayer key="new-viewer:episode" contentKey="episode:two" src="/media/two.mp4" viewerId="other" title="下一集" />);
  await act(async () => { resolve(new Response(null, { status: 404 })); });
  expect(screen.queryByRole("alert")).toBeNull(); expect(screen.getByTestId<HTMLVideoElement>("native-video")).toHaveAttribute("src", "/media/two.mp4");
});

// HEAD 成功后浏览器也可能永远不产生元数据，此时必须恢复人工重试入口。
it("explains a reload timeout instead of leaving the retry action disabled forever", async () => {
  mountPlayer(); fail(screen.getByTestId<HTMLVideoElement>("native-video")); await screen.findByRole("alert");
  fireEvent.click(screen.getByRole("button", { name: "重新加载视频" })); await act(async () => {});
  expect(screen.getByRole("button", { name: "重新加载视频" })).toBeDisabled();
  await act(async () => { await vi.advanceTimersByTimeAsync(15000); });
  expect(screen.getByRole("alert")).toHaveTextContent("重新加载超时");
  expect(screen.getByRole("button", { name: "重新加载视频" })).toBeEnabled();
});

// 会话服务网络悬挂不能让页面永远显示“正在检查”，也不能误提示登录失效。
it("shows a Chinese timeout when the session check never returns", async () => {
  render(<ViewerContext.Provider value={{ revision: 0, authenticated: true, viewerId: "viewer", discoveryPending: false,
    validate: () => new Promise(() => {}), expire: vi.fn(), recordScope: vi.fn(), syncProgress: vi.fn().mockResolvedValue(false), progressReady: true }}>
    <VideoPlayer contentKey="movie:one" src="/media/one.mp4" viewerId="viewer" title="私密影片" />
  </ViewerContext.Provider>);
  fail(screen.getByTestId<HTMLVideoElement>("native-video")); await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
  expect(screen.getByRole("alert")).toHaveTextContent("超时");
  expect(screen.getByRole("alert")).not.toHaveTextContent("登录已失效");
});

// 浏览器可能先清零并触发暂停，随后才分发 error；该事件顺序不能抹掉最后有效位置。
it("preserves the last valid position when a media failure resets time before its error event", async () => {
  mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video");
  position(video, 175); fireEvent.timeUpdate(video);
  Object.defineProperty(video, "error", { configurable: true, value: { code: 2 } });
  position(video, 0); fireEvent.pause(video); fireEvent.timeUpdate(video); fireEvent.error(video);
  await screen.findByRole("alert"); expect(getProgress("movie:one")?.position).toBe(175);
  fireEvent.click(screen.getByRole("button", { name: "重新加载视频" })); await act(async () => {});
  fireEvent.loadedMetadata(video); expect(video.currentTime).toBe(175);
});

// 用户在重载元数据尚未到达时选择从头，待恢复位置必须同步变为零。
it("honors start over chosen while reload metadata is still pending", async () => {
  saveProgress("movie:one", 130, 600); mountPlayer(); const video = screen.getByTestId<HTMLVideoElement>("native-video");
  fail(video); await screen.findByRole("alert"); fireEvent.click(screen.getByRole("button", { name: "重新加载视频" }));
  await act(async () => {}); fireEvent.click(screen.getByRole("button", { name: "从头播放" }));
  position(video, 0); fireEvent.loadedMetadata(video); expect(video.currentTime).toBe(0);
});

// 登录用户从续播链接进入且首次加载失败时，恢复后仍必须保存新的播放进度与完成状态。
it("persists progress after a signed-in resume entry fails before its first metadata", async () => {
  saveProgress("movie:one", 130, 600, undefined, "viewer");
  render(<VideoPlayer contentKey="movie:one" src="/media/one.mp4" viewerId="viewer" resume title="继续观看" />);
  const video = screen.getByTestId<HTMLVideoElement>("native-video"); fail(video); await screen.findByRole("alert");
  fireEvent.click(screen.getByRole("button", { name: "重新加载视频" })); await act(async () => {});
  position(video, 0); fireEvent.loadedMetadata(video); expect(video.currentTime).toBe(130);
  Object.defineProperty(video, "error", { configurable: true, value: null });
  fireEvent.play(video); position(video, 190); fireEvent.pause(video);
  expect(getProgress("movie:one", undefined, "viewer")?.position).toBe(190);
  fireEvent.ended(video); expect(getProgress("movie:one", undefined, "viewer")?.completed).toBe(true);
});
