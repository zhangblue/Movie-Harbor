import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { JASSUBOptions } from "jassub";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "../app/App";
import { json, movie, series, serve } from "../test/fixtures";
import { getProgress, getRecentEpisode, saveProgress, setRecentEpisode } from "./progressStore";

// 记录字幕渲染器创建、挂载和销毁，让播放页测试可以验证生命周期。
const ssaRenderer = vi.hoisted(() => ({
  create: vi.fn(),
  setVideo: vi.fn(async () => {}),
  destroy: vi.fn(async () => {}),
  terminate: vi.fn(),
  ready: vi.fn<() => Promise<void>>(),
  worker: null as EventTarget | null,
}));
vi.mock("jassub", () => ({
  // 模拟异步就绪的浏览器渲染器，在播放页启动字幕时记录传入的脚本。
  default: class {
    ready = ssaRenderer.ready();
    _worker = Object.assign(new EventTarget(), { terminate: ssaRenderer.terminate });
    setVideo = ssaRenderer.setVideo;
    destroy = ssaRenderer.destroy;

    // 初始化时记录播放器传入的选项，供测试观察 Worker 和字幕生命周期。
    constructor(options: JASSUBOptions) {
      ssaRenderer.create(options);
      ssaRenderer.worker = this._worker;
    }
  },
}));

// 用最小 WOFF2 文件头模拟站内字体响应，渲染器替身只检查应用加载行为。
function mockSubtitleFont(url: URL): Response | undefined {
  if (url.pathname.endsWith("/NotoSansSC-Regular.woff2")) return new Response("wOF2");
}

// 播放器测试中设置媒体时间和时长，模拟浏览器播放状态。
function setMediaTime(video: HTMLVideoElement, currentTime: number, duration = 600) {
  Object.defineProperty(video, "duration", { configurable: true, value: duration });
  video.currentTime = currentTime;
}

// 播放测试中模拟浏览器 Storage 的内存实现，隔离测试记录。
class MemoryStorage implements Storage {
  #items = new Map<string, string>();
  // 读取内存存储的条目数，供测试检查存储状态。
  get length() { return this.#items.size; }
  // 清空模拟存储，供测试重置数据。
  clear() { this.#items.clear(); }
  // 从模拟存储读取键值，供播放进度测试使用。
  getItem(key: string) { return this.#items.get(key) ?? null; }
  // 按索引读取模拟存储键，供存储接口测试使用。
  key(index: number) { return [...this.#items.keys()][index] ?? null; }
  // 从模拟存储删除键值，供播放进度测试使用。
  removeItem(key: string) { this.#items.delete(key); }
  // 将键值写入模拟存储，供播放进度测试使用。
  setItem(key: string, value: string) { this.#items.set(key, value); }
}

// 播放用例开始时安装内存存储、媒体替身及可推进时钟，隔离恢复进度场景。
beforeEach(() => {
  vi.clearAllMocks();
  ssaRenderer.ready.mockResolvedValue(undefined);
  ssaRenderer.worker = null;
  vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
  vi.spyOn(HTMLMediaElement.prototype, "load").mockImplementation(() => {});
  vi.stubGlobal("localStorage", new MemoryStorage());
  localStorage.clear();
  vi.useFakeTimers({ shouldAdvanceTime: true });
});
// 播放用例结束后卸载播放器并恢复时钟、存储和路由，触发真实组件清理。
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  window.history.replaceState(null, "", "/");
});

// 验证 SSA 和 ASS 默认交给 JASSUB，关掉字幕释放渲染器，且播放页面继续使用 Artplayer 控制栏。
it.each(["ssa", "ass"])("renders %s by default and releases the renderer when captions are hidden", async (extension) => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  const path = `/media/subtitle/ab/ab000000000000000000000000000001.${extension}`;
  serve((url) => mockSubtitleFont(url) ?? (url.pathname === path ? new Response("[Script Info]\n; SSA") : json({ ...movie, subtitle_url: path })));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  const view = render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  expect(video.querySelector("track")).toBeNull();
  await waitFor(() => expect(ssaRenderer.setVideo).toHaveBeenCalledWith(video));
  expect(ssaRenderer.create).toHaveBeenCalledWith(expect.objectContaining({ subContent: "[Script Info]\n; SSA" }));
  await user.click(screen.getByRole("button", { name: "隐藏字幕" }));
  expect(ssaRenderer.destroy).toHaveBeenCalledTimes(1);
  expect(video.closest(".art-video-player")).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "显示字幕" }));
  await waitFor(() => expect(ssaRenderer.setVideo).toHaveBeenCalledTimes(2));
  // 不支持容器原生全屏时，网页全屏仍包含刚创建的字幕层。
  await user.click(screen.getByRole("button", { name: "切换全屏" }));
  expect(video.closest(".video-stage")).toHaveClass("ssa-viewport-fullscreen");
  await user.keyboard("{Escape}");
  expect(video.closest(".video-stage")).not.toHaveClass("ssa-viewport-fullscreen");
  view.unmount();
  expect(ssaRenderer.destroy).toHaveBeenCalledTimes(2);
});

// 验证读取 SSA 失败会显示字幕提示，视频仍能就绪并允许播放。
it("keeps the video available when its SSA file cannot be fetched", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  const path = "/media/subtitle/ab/ab000000000000000000000000000002.ssa";
  serve((url) => url.pathname === path ? json({}, 404) : json({ ...movie, subtitle_url: path }));
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  expect(await screen.findByText("字幕加载失败，视频仍可播放。")).toBeVisible();
  expect(ssaRenderer.create).not.toHaveBeenCalled();
  fireEvent.canPlay(video);
  expect(video.closest(".art-video-player")).toBeInTheDocument();
});

// 验证尚未就绪的 Worker 出错后可立即释放，并向播放页报告字幕故障。
it("terminates a failed SSA worker when readiness never settles", async () => {
  ssaRenderer.ready.mockReturnValueOnce(new Promise(() => {}));
  window.history.replaceState(null, "", "/movies/movie-1/play");
  const path = "/media/subtitle/ab/ab000000000000000000000000000003.ssa";
  serve((url) => mockSubtitleFont(url) ?? (url.pathname === path ? new Response("[Script Info]\n; SSA") : json({ ...movie, subtitle_url: path })));
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  await waitFor(() => expect(ssaRenderer.worker).not.toBeNull());
  act(() => { ssaRenderer.worker?.dispatchEvent(new Event("error")); });
  expect(await screen.findByText("字幕加载失败，视频仍可播放。")).toBeVisible();
  expect(ssaRenderer.terminate).toHaveBeenCalledTimes(1);
  expect(video.closest(".art-video-player")).toBeInTheDocument();
});

// 验证静态文件回退到站点 HTML 时，提示字体不可用并保持视频独立播放。
it("handles an SSA font request that returns the website HTML", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  const path = "/media/subtitle/ab/ab000000000000000000000000000004.ssa";
  serve((url) => {
    if (mockSubtitleFont(url)) return new Response("<!doctype html>", { headers: { "Content-Type": "text/html" } });
    return url.pathname === path ? new Response("[Script Info]\n; SSA") : json({ ...movie, subtitle_url: path });
  });
  render(<App />);
  expect(await screen.findByText("字幕加载失败，视频仍可播放。")).toBeVisible();
  expect(ssaRenderer.create).not.toHaveBeenCalled();
});

// 验证从 SSA 单集切到 WebVTT 单集时销毁旧画布，并恢复新单集的原生字幕轨。
it("removes the SSA renderer when switching to an episode with a native track", async () => {
  window.history.replaceState(null, "", "/series/series-1/play/ep-1");
  const path = "/media/subtitle/ab/ab000000000000000000000000000001.ssa";
  serve((url) => mockSubtitleFont(url) ?? (url.pathname === path ? new Response("[Script Info]\n; SSA") : json({
    ...series, seasons: [{ id: "season-1", number: 1, episodes: [
      { id: "ep-1", number: 1, name: "启程", duration_seconds: 10, video_url: "/media/ep-1", subtitle_url: path },
      { id: "ep-2", number: 2, name: "灯塔", duration_seconds: 10, video_url: "/media/ep-2", subtitle_url: "/media/subtitle/next.vtt" },
    ] }],
  })));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);
  await waitFor(() => expect(ssaRenderer.setVideo).toHaveBeenCalledTimes(1));
  await user.click(screen.getByRole("button", { name: /^下一集/ }));
  expect(ssaRenderer.destroy).toHaveBeenCalledTimes(1);
  expect(screen.getByTestId("native-video").querySelector("track")).toHaveAttribute("src", "/media/subtitle/next.vtt");
});

// 验证：从电影详情进入播放并保留返回导航和公开媒体地址。
it("opens movie playback from details, preserves back navigation, and uses the public media URL", async () => {
  window.history.replaceState(null, "", "/movies/movie-1");
  serve((url) => url.pathname === "/api/catalog/movies/movie-1" ? json(movie) : json({}, 404));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);

  await user.click(await screen.findByRole("link", { name: "播放电影" }));
  expect(window.location.pathname).toBe("/movies/movie-1/play");
  const back = await screen.findByRole("link", { name: "返回电影详情" });
  expect(back).toHaveAttribute("href", "/movies/movie-1");
  expect(back).toHaveClass("pill");
  expect(back).toHaveTextContent(/^返回电影详情$/);
  expect(screen.getByRole("heading", { level: 1, name: movie.name }).closest(".page-heading")).toContainElement(back);
  expect(screen.getByTestId("native-video")).toHaveAttribute("src", "/media/video-1");
  expect(screen.getByTestId("native-video").querySelector("track")).toBeNull();
  expect(screen.queryByText(/字幕|转码/)).not.toBeInTheDocument();
  await user.click(back);
  expect(window.location.pathname).toBe("/movies/movie-1");
});

// 验证默认轨使用后台提供的字幕，应对轨道加载出错时维持视频正常播放。
it("renders one default native track and keeps subtitle failure separate from video playback", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  serve(() => json({ ...movie, subtitle_url: "/media/subtitle/movie.vtt" }));
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  const tracks = video.querySelectorAll("track");
  expect(tracks).toHaveLength(1);
  const [track] = Array.from(tracks);
  expect(track).toHaveAttribute("kind", "subtitles");
  expect(track).toHaveAttribute("default");
  expect(track).toHaveAttribute("src", "/media/subtitle/movie.vtt");
  fireEvent.canPlay(video);
  fireEvent.error(track);
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(video.closest(".art-video-player")).toBeInTheDocument();
  expect(video).toHaveAttribute("src", "/media/video-1");
});

// 验证切集以目标单集自己的字幕为准，无字幕的下一集不会复用旧轨道。
it("switches to each episode's native track and clears it when the next episode has no subtitle", async () => {
  window.history.replaceState(null, "", "/series/series-1/play/ep-1");
  serve(() => json({ ...series, seasons: [
    { id: "season-1", number: 1, episodes: [
      { id: "ep-1", number: 1, name: "启程", duration_seconds: 2100, video_url: "/media/ep-1", subtitle_url: "/media/subtitle/ep-1.vtt" },
      { id: "ep-2", number: 2, name: "灯塔", duration_seconds: 2400, video_url: "/media/ep-2", subtitle_url: "/media/subtitle/ep-2.vtt" },
      { id: "ep-3", number: 3, name: "归途", duration_seconds: 1800, video_url: "/media/ep-3", subtitle_url: null },
    ] },
  ] }));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);
  const first = await screen.findByTestId<HTMLVideoElement>("native-video");
  expect(first.querySelector("track")).toHaveAttribute("src", "/media/subtitle/ep-1.vtt");
  await user.click(screen.getByRole("button", { name: /^下一集/ }));
  const second = screen.getByTestId<HTMLVideoElement>("native-video");
  expect(second.querySelector("track")).toHaveAttribute("src", "/media/subtitle/ep-2.vtt");
  await user.click(screen.getByRole("button", { name: /^下一集/ }));
  expect(screen.getByTestId("native-video").querySelector("track")).toBeNull();
});

// 验证：提供继续或从头选择，仅在元数据就绪后安全恢复位置。
it("offers continue or start over and restores only after metadata is ready with a safe clamp", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  saveProgress("movie:movie-1", 580, 900);
  serve(() => json(movie));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  expect(video.currentTime).toBe(0);

  await user.click(screen.getByRole("button", { name: "继续播放" }));
  setMediaTime(video, 0, 500);
  fireEvent.loadedMetadata(video);
  expect(video.currentTime).toBe(500);

  // 卸载会保存进度并释放媒体源，因此先留下可恢复的位置供重新进入时验证。
  setMediaTime(video, 350, 900);
  cleanup();
  render(<App />);
  const replacement = await screen.findByTestId<HTMLVideoElement>("native-video");
  await user.click(screen.getByRole("button", { name: "从头播放" }));
  setMediaTime(replacement, 0, 500);
  fireEvent.loadedMetadata(replacement);
  expect(replacement.currentTime).toBe(0);
  expect(getProgress("movie:movie-1")).toBeNull();
});

// 验证：元数据先就绪、访客随后选择继续时仍恢复位置。
it("restores when metadata becomes ready before the visitor chooses continue", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  saveProgress("movie:movie-1", 120, 900);
  serve(() => json(movie));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  setMediaTime(video, 0, 500);
  Object.defineProperty(video, "readyState", { configurable: true, value: HTMLMediaElement.HAVE_METADATA });
  fireEvent.loadedMetadata(video);

  await user.click(screen.getByRole("button", { name: "继续播放" }));
  expect(video.currentTime).toBe(120);
});

// 验证：访客选择恢复方式前保留旧进度并禁用原生控制。
it("preserves saved progress and blocks the player controls until a resume choice is made", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  saveProgress("movie:movie-1", 120, 900);
  serve(() => json(movie));
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  setMediaTime(video, 0, 500);
  fireEvent.loadedMetadata(video);

  expect(video.closest("[inert]")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "继续播放" })).toHaveFocus();
  fireEvent(window, new Event("pagehide"));
  expect(getProgress("movie:movie-1")?.position).toBe(120);
});

// 验证：播放时间更新每五秒持久化并在暂停或页面隐藏时立即保存。
it("throttles timeupdate writes to five seconds and flushes on pause and pagehide", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  serve(() => json(movie));
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  setMediaTime(video, 40);
  fireEvent.loadedMetadata(video);
  fireEvent.timeUpdate(video);
  expect(getProgress("movie:movie-1")).toBeNull();

  act(() => vi.advanceTimersByTime(4_500));
  fireEvent.timeUpdate(video);
  expect(getProgress("movie:movie-1")).toBeNull();
  act(() => vi.advanceTimersByTime(500));
  fireEvent.timeUpdate(video);
  expect(getProgress("movie:movie-1")?.position).toBe(40);

  setMediaTime(video, 75);
  fireEvent.pause(video);
  expect(getProgress("movie:movie-1")?.position).toBe(75);
  setMediaTime(video, 95);
  fireEvent(window, new Event("pagehide"));
  expect(getProgress("movie:movie-1")?.position).toBe(95);
});

// 验证：接近结尾仍保存位置，播放结束时保留完成状态。
it("keeps near-end progress and marks the content completed on ended", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  serve(() => json(movie));
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  setMediaTime(video, 571, 600);
  fireEvent.pause(video);
  expect(getProgress("movie:movie-1")?.position).toBe(571);
  fireEvent.ended(video);
  expect(getProgress("movie:movie-1")).toMatchObject({ position: 571, completed: true });
  cleanup();
  expect(getProgress("movie:movie-1")).toMatchObject({ position: 571, completed: true });
});

// 验证：完成单集后游标指向下一集，最后一集只保持完成且不自动跳转。
it("moves the series cursor to the next episode after completion without autoplay", async () => {
  window.history.replaceState(null, "", "/series/series-1/play/ep-2");
  serve(() => json(series)); render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  setMediaTime(video, 500, 500); fireEvent.ended(video);
  expect(getRecentEpisode("series:series-1")).toBe("ep-3");
  expect(window.location.pathname).toBe("/series/series-1/play/ep-2");
});

// 验证：定位最近单集、隔离单集进度并按顺序和历史导航。
it("deep-links to the recent episode, keeps episode keys isolated, and navigates ordered boundaries with history", async () => {
  window.history.replaceState(null, "", "/series/series-1/play");
  setRecentEpisode("series:series-1", "ep-2");
  saveProgress("episode:ep-1", 40, 500);
  saveProgress("episode:ep-2", 80, 500);
  serve(() => json(series));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);

  const heading = await screen.findByRole("heading", { name: "第 3 集 · 灯塔" });
  const back = screen.getByRole("link", { name: "返回剧集详情" });
  expect(back).toHaveAttribute("href", "/series/series-1");
  expect(back).toHaveClass("pill");
  expect(back).toHaveTextContent(/^返回剧集详情$/);
  expect(heading.closest(".page-heading")).toContainElement(back);
  await waitFor(() => expect(window.location.pathname).toBe("/series/series-1/play/ep-2"));
  expect(screen.getByRole("button", { name: "下一集：第 1 集 · 归途" })).toBeEnabled();
  await user.click(screen.getByRole("button", { name: "上一集：第 1 集 · 启程" }));
  expect(window.location.pathname).toBe("/series/series-1/play/ep-1");
  expect(screen.getByRole("button", { name: "上一集" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "下一集：第 3 集 · 灯塔" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "继续播放" })).toBeInTheDocument();
  expect(getProgress("episode:ep-2")?.position).toBe(80);

  act(() => window.history.back());
  act(() => window.dispatchEvent(new PopStateEvent("popstate")));
  expect(await screen.findByRole("heading", { name: "第 3 集 · 灯塔" })).toBeInTheDocument();
});

// 验证：前后集存在时显示名称，同时保留边界按钮标签。
it("shows each available adjacent episode name while retaining boundary labels", async () => {
  window.history.replaceState(null, "", "/series/series-1/play/ep-2");
  serve(() => json({ ...series, seasons: series.seasons.filter((season) => season.number === 1) }));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);

  await screen.findByRole("heading", { name: "第 3 集 · 灯塔" });
  const previous = screen.getByRole("button", { name: "上一集：第 1 集 · 启程" });
  expect(previous).toBeEnabled();
  expect(previous).toHaveTextContent("上一集：第 1 集 · 启程");
  expect(screen.getByRole("button", { name: "下一集" })).toBeDisabled();

  await user.click(previous);
  expect(screen.getByRole("button", { name: "上一集" })).toBeDisabled();
  const next = screen.getByRole("button", { name: "下一集：第 3 集 · 灯塔" });
  expect(next).toBeEnabled();
  expect(next).toHaveTextContent("下一集：第 3 集 · 灯塔");
});

// 验证：剧名位于选集标题上方，跨季播放后仍显示当前剧名。
it("selects episodes in season and episode order and disables the final next button", async () => {
  window.history.replaceState(null, "", "/series/series-1/play/ep-1");
  serve(() => json(series));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);
  await screen.findByRole("heading", { name: "第 1 集 · 启程" });
  const picker = within(screen.getByRole("complementary", { name: "选集" }));
  const seriesName = picker.getByText(series.name, { exact: true });
  expect(seriesName).toBeVisible();
  expect(seriesName.nextElementSibling).toBe(picker.getByRole("heading", { name: "选集" }));
  expect(within(screen.getByRole("complementary", { name: "选集" })).getAllByRole("button", { name: /第 \d 集 ·/ }).map((item) => item.textContent))
    .toEqual(["第 1 集 · 启程", "第 3 集 · 灯塔"]);
  await user.click(screen.getByRole("button", { name: "第 2 季" }));
  expect(screen.getByRole("button", { name: "第 1 集 · 归途" })).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "第 1 集 · 归途" }));
  expect(screen.getByRole("button", { name: "下一集" })).toBeDisabled();
  expect(window.location.pathname).toBe("/series/series-1/play/ep-3");
  expect(within(screen.getByRole("complementary", { name: "选集" })).getByText(series.name, { exact: true })).toBeVisible();
  await user.click(screen.getByRole("button", { name: "上一集：第 3 集 · 灯塔" }));
  expect(screen.getByRole("button", { name: "第 1 季" })).toHaveAttribute("aria-pressed", "true");
  expect(within(screen.getByRole("complementary", { name: "选集" })).getAllByRole("button", { name: /第 \d 集 ·/ }).map((item) => item.textContent))
    .toEqual(["第 1 集 · 启程", "第 3 集 · 灯塔"]);
});

// 验证：离开并返回单集时不恢复之前浏览的季筛选。
it("does not revive a previously browsed season after navigating away and back to an episode", async () => {
  window.history.replaceState(null, "", "/series/series-1/play/ep-1");
  serve(() => json(series));
  const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
  render(<App />);
  await screen.findByRole("heading", { name: "第 1 集 · 启程" });
  await user.click(screen.getByRole("button", { name: "第 2 季" }));
  await user.click(screen.getByRole("button", { name: "下一集：第 3 集 · 灯塔" }));
  await user.click(screen.getByRole("button", { name: "上一集：第 1 集 · 启程" }));

  expect(screen.getByRole("button", { name: "第 1 季" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: "第 1 集 · 启程" })).toHaveAttribute("aria-current", "true");
});

// 验证：拒绝编码错误的单集深链，不替换为最近观看单集。
it("rejects a malformed encoded episode deep link instead of replacing it with a recent episode", async () => {
  window.history.replaceState(null, "", "/series/series-1/play/%");
  setRecentEpisode("series:series-1", "ep-2");
  serve(() => json(series));
  render(<App />);
  expect(screen.getByRole("heading", { name: "404 · 内容不存在" })).toBeInTheDocument();
  expect(window.location.pathname).toBe("/series/series-1/play/%");
});

// 验证：明确展示视频可播放状态和播放错误。
it("shows explicit readiness and playback error messages", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play");
  serve(() => json(movie));
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  expect(screen.getByRole("status")).toHaveTextContent("正在加载视频");
  fireEvent.canPlay(video);
  expect(screen.getByRole("status")).toHaveTextContent("视频已可以播放");
  fireEvent.error(video);
  expect(await screen.findByRole("alert")).toHaveTextContent("暂时无法播放此视频，请重试");
  expect(screen.getByRole("button", { name: "重新加载视频" })).toBeEnabled();
});

// 验证续播链接只定位；用户手动播放后才保存新的观看进度。
it("seeks to signed-in history progress and waits for manual playback", async () => {
  window.history.replaceState(null, "", "/movies/movie-1/play?resume=1");
  saveProgress("movie:movie-1", 25, 200, undefined, "viewer");
  const saved = getProgress("movie:movie-1", undefined, "viewer");
  const play = vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue();
  // 会话与详情分别由现有 API 路径返回。
  vi.stubGlobal("fetch", (input: string) => Promise.resolve(input.endsWith("/api/viewer/session")
    ? json({ viewer_id: "viewer", username: "Summer", csrf_token: "csrf" }) : json({ ...movie, subtitle_url: "/media/subtitle/movie.vtt" })));
  render(<App />);
  const video = await screen.findByTestId<HTMLVideoElement>("native-video");
  setMediaTime(video, 0, 200);
  fireEvent.loadedMetadata(video);
  expect(video.currentTime).toBe(25);
  fireEvent.loadedMetadata(video);
  expect(play).not.toHaveBeenCalled();
  expect(video.querySelector("track")).toHaveAttribute("default");
  expect(video.closest("[inert]")).toBeNull();
  expect(screen.queryByRole("button", { name: "继续播放" })).toBeNull();
  await act(async () => { await vi.advanceTimersByTimeAsync(5_001); });
  fireEvent.timeUpdate(video);
  expect(getProgress("movie:movie-1", undefined, "viewer")).toEqual(saved);
  fireEvent.play(video);
  setMediaTime(video, 40, 200);
  fireEvent.pause(video);
  expect(getProgress("movie:movie-1", undefined, "viewer")?.position).toBe(40);
});
