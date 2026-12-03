import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "../app/App";
import { deferred, json, series } from "../test/fixtures";
import { getProgress, markProgressRemoved, saveProgress } from "../player/progressStore";

// 模拟不同日期上的两条进度，包含接近片尾的具体单集。
const episode = {
  kind: "episode", id: "episode-1", name: "回声", series_id: "series-1", series_name: "航线",
  season_number: 2, episode_number: 4, position_seconds: 99.9, duration_seconds: 100,
  poster_url: "/media/poster/series.webp", year: null, is_private: true,
  updated_at: new Date(2026, 11, 3, 0, 1).toISOString(),
};
const movie = {
  kind: "movie", id: "movie-1", name: "远方来信", position_seconds: 0.5, duration_seconds: 100,
  poster_url: null, year: 2025, is_private: false,
  updated_at: new Date(2026, 11, 2, 23, 59).toISOString(),
};

// 提供真实应用的网络边界，按需控制账号与历史请求结果。
function server(options: { anonymous?: boolean; completed?: boolean; delayed?: Promise<Response>; changeAccount?: boolean; failRequests?: boolean } = {}) {
  const items = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => items.set(key, value),
  });
  let authenticated = !options.anonymous;
  let appendAttempt = 0;
  let historyRequested = false;
  vi.stubGlobal("fetch", async (input: string, init?: RequestInit) => {
    const url = new URL(input, "http://localhost");
    switch (url.pathname) {
      case "/api/viewer/session": return authenticated ? json({ viewer_id: "history-viewer", username: "Summer", csrf_token: "token" }) : json({}, 401);
      case "/api/viewer/logout": authenticated = false; return new Response(null, { status: 204 });
      case "/api/viewer/history": {
        const page = Number(url.searchParams.get("page"));
        historyRequested = true;
        if (page === 2 && options.failRequests && ++appendAttempt === 1) return json({}, 503);
        const query = url.searchParams.get("q");
        if (query === "航线") return json({ page, size: 20, total: 1, items: page === 1 ? [episode] : [] });
        if (query) return json({ page, size: 20, total: 0, items: [] });
        return options.delayed ?? json({ page, size: 20, total: 21, items: page === 1 ? [movie, episode] : [movie] });
      }
      case "/api/viewer/progress/merge": return json({ progress: [], cursors: [], results: [] });
      case "/api/viewer/progress": {
        if (options.failRequests) return json({}, 503);
        if (options.changeAccount && new Headers(init?.headers).get("x-viewer-id") === "history-viewer") return json({}, 409);
        return json({ progress: [{ ...episode, completed: !!options.completed }], cursors: [], results: [] });
      }
      case "/api/catalog/series/series-1": return json(series);
      case "/api/catalog": return json({ page: 1, size: 20, total: 0, items: [] });
      case "/api/catalog/facets": return json({ genres: [], years: [] });
      default: return json({}, 404);
    }
  });
  vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
  vi.spyOn(HTMLMediaElement.prototype, "load").mockImplementation(() => {});
  return () => historyRequested;
}

// 清理导航和账号缓存，确保各测试独立。
afterEach(() => {
  cleanup(); vi.unstubAllGlobals(); vi.restoreAllMocks();
  window.history.replaceState(null, "", "/");
});

// 确保其他标签页更换登录 Cookie 后，不能以旧账号页面续播新账号的进度。
it("binds a resume request to the account displayed by the history page", async () => {
  server({ changeAccount: true });
  window.history.replaceState(null, "", "/history");
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: /回声/ }));
  expect(await screen.findByRole("alert")).toHaveTextContent("无法读取续播进度");
  expect(location.pathname).toBe("/history");
});
// 验证不同日期的条目共用一个网格，最近的在前，追加页不会重复。
it("shows one newest-first grid and merges repeated entries across pages", async () => {
  server();
  render(<App />);
  fireEvent.click(await screen.findByRole("link", { name: "观看历史" }));
  const grid = await screen.findByRole("list", { name: "未播完的影片" });
  const cards = within(grid).getAllByRole("button");
  expect(cards[0]).toHaveAccessibleName(/航线.*回声/);
  expect(cards[1]).toHaveAccessibleName(/远方来信/);
  expect(screen.queryByRole("heading", { name: /^2026-/ })).not.toBeInTheDocument();
  expect(within(grid).getByText("已观看 99%")).toBeInTheDocument();
  expect(within(grid).getByText("已观看 <1%")).toBeInTheDocument();
  expect(within(cards[0]).getByText("私密")).toHaveClass("privacy-badge");
  expect(within(cards[1]).queryByText("私密")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "加载更多" }));
  await waitFor(() => expect(screen.queryByRole("button", { name: "加载更多" })).not.toBeInTheDocument());
  expect(screen.getAllByText("远方来信")).toHaveLength(1);
  expect(within(grid).getAllByRole("button")).toHaveLength(2);
});

// 验证搜索从第一页读取匹配项，清空后恢复完整列表，并区分无匹配结果。
it("searches history by title and resets pagination", async () => {
  server();
  window.history.replaceState(null, "", "/history");
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "加载更多" }));
  await waitFor(() => expect(screen.queryByRole("button", { name: "加载更多" })).not.toBeInTheDocument());
  const search = screen.getByRole("searchbox", { name: "影片名称" });
  fireEvent.change(search, { target: { value: " 航线 " } });
  await waitFor(() => expect(screen.queryByRole("button", { name: /远方来信/ })).not.toBeInTheDocument());
  expect(await screen.findByRole("button", { name: /航线/ })).toBeEnabled();
  fireEvent.change(search, { target: { value: "不存在" } });
  expect(await screen.findByText("没有找到匹配的观看记录")).toBeVisible();
  fireEvent.change(search, { target: { value: "" } });
  expect(await screen.findByRole("button", { name: /远方来信/ })).toBeEnabled();
  expect(screen.getByRole("button", { name: "加载更多" })).toBeEnabled();
});

// 验证日期与进度同在海报内，日期采用设备本地时间，缺图时两者仍可见。
it("shows the local watch date and progress on the poster frame", async () => {
  server();
  window.history.replaceState(null, "", "/history");
  render(<App />);
  const entry = await screen.findByRole("button", { name: /回声/ });
  const poster = within(entry).getByRole("img", { name: "航线海报" });
  expect(poster).toHaveAttribute("src", "/media/poster/series.webp");
  const lastWatched = within(entry).getByText("2026-12-03", { exact: true });
  expect(lastWatched).toHaveAttribute("datetime", episode.updated_at);
  expect(poster.parentElement).toContainElement(lastWatched);
  expect(poster.parentElement).toContainElement(within(entry).getByText("已观看 99%"));
  fireEvent.error(poster);
  expect(entry.querySelector(".poster-blank")).toBeInTheDocument();
  expect(within(entry).getByText("2026-12-03", { exact: true })).toBeVisible();
  expect(within(entry).getByText("已观看 99%")).toBeInTheDocument();
  const movieCard = screen.getByRole("button", { name: /远方来信/ });
  expect(movieCard.querySelector(".poster-blank")).toBeInTheDocument();
  expect(within(movieCard).getByText("2026-12-02", { exact: true })).toBeVisible();
  expect(within(movieCard).getByText("电影 · 2025")).toBeInTheDocument();
  const back = screen.getByRole("link", { name: "返回首页" });
  expect(back).toHaveTextContent(/^← 返回首页$/);
  fireEvent.click(back);
  expect(location.pathname).toBe("/");
});

// 验证点击后用最新进度进入明确指定的单集。
it("opens the exact episode for resume", async () => {
  server();
  window.history.replaceState(null, "", "/history");
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: /回声/ }));
  await screen.findByRole("link", { name: "观看历史" });
  await vi.waitFor(() => expect(location.pathname + location.search).toBe("/series/series-1/play/episode-1?resume=1"));
});

// 验证续播复核保留较新的本机位置，即使本机记录还没同步。
it("keeps a newer local playback position on resume", async () => {
  server();
  window.history.replaceState(null, "", "/history");
  render(<App />);
  const entry = await screen.findByRole("button", { name: /回声/ });
  vi.spyOn(Date, "now").mockReturnValueOnce(Date.parse(episode.updated_at) + 1_000);
  saveProgress("episode:episode-1", 70, 100, undefined, "history-viewer", "series-1");
  fireEvent.click(entry);
  await waitFor(() => expect(location.pathname).toContain("/play/episode-1"));
  expect(getProgress("episode:episode-1", undefined, "history-viewer")?.position).toBe(70);
});

// 验证较新的本地整剧移除不会被服务器缓存中的旧单集重建。
it("does not restore an episode after a newer local series removal", async () => {
  server();
  window.history.replaceState(null, "", "/history");
  render(<App />);
  const entry = await screen.findByRole("button", { name: /回声/ });
  vi.spyOn(Date, "now").mockReturnValueOnce(Date.parse(episode.updated_at) + 1_000);
  markProgressRemoved("series", "series-1", undefined, "history-viewer");
  fireEvent.click(entry);
  expect(await screen.findByText("观看记录已更新")).toBeInTheDocument();
  expect(location.pathname).toBe("/history");
  expect(getProgress("episode:episode-1", undefined, "history-viewer")).toBeNull();
});

// 验证另一设备已完成的条目不再导航到播放器。
it("refreshes history when another device completed playback", async () => {
  server({ completed: true });
  window.history.replaceState(null, "", "/history");
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: /回声/ }));
  expect(await screen.findByText("观看记录已更新")).toBeInTheDocument();
  expect(location.pathname).toBe("/history");
});

// 验证加载更多和续播先后失败时，列表仍能重试同一页。
it("keeps the retry for an appended page after a resume failure", async () => {
  server({ failRequests: true });
  window.history.replaceState(null, "", "/history");
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: "加载更多" }));
  await screen.findByRole("button", { name: "重试" });
  fireEvent.click(screen.getByRole("button", { name: /回声/ }));
  await screen.findByText("无法读取续播进度，请再次点击视频重试。");
  fireEvent.click(screen.getByRole("button", { name: "重试" }));
  await waitFor(() => expect(screen.queryByRole("button", { name: "加载更多" })).not.toBeInTheDocument());
  expect(screen.getAllByText("远方来信")).toHaveLength(1);
});

// 验证退出时即使旧历史迟到，也只显示登录提示。
it("discards history returned after sign-out", async () => {
  const response = deferred<Response>();
  const requested = server({ delayed: response.promise });
  window.history.replaceState(null, "", "/history");
  render(<App />);
  await waitFor(() => expect(requested()).toBe(true));
  fireEvent.click(await screen.findByRole("button", { name: "退出登录" }));
  expect(await screen.findByRole("button", { name: "登录" })).toBeEnabled();
  await act(async () => response.resolve(json({ page: 1, size: 20, total: 1, items: [episode] })));
  expect(screen.queryByText("回声")).not.toBeInTheDocument();
});
