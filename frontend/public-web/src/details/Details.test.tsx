import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "../app/App";
import { deferred, json, movie, series, serve } from "../test/fixtures";

// 详情测试结束后卸载页面并恢复全局替身，隔离后续数据和请求。
afterEach(() => { cleanup(); vi.unstubAllGlobals(); window.history.replaceState(null, "", "/"); });

// 验证电影和剧集详情都在主标题右侧放置与历史页同款的返回入口。
it.each([
  ["/movies/movie-1", movie],
  ["/series/series-1", series],
])("places the home link beside the title on %s", async (path, detail) => {
  window.history.replaceState(null, "", path);
  serve((url) => url.pathname === `/api/catalog${path}` ? json(detail) : json({}, 404));
  render(<App />);
  const heading = await screen.findByRole("heading", { level: 1, name: detail.name });
  const back = screen.getByRole("link", { name: "返回首页" });
  expect(back).toHaveClass("pill");
  expect(back).toHaveTextContent(/^返回首页$/);
  expect(heading.closest(".page-heading")).toContainElement(back);
  fireEvent.click(back);
  expect(window.location.pathname).toBe("/");
});

// 验证：从深链加载电影详情、全部题材、时长和公开播放入口。
it("loads movie details from a deep link with all genres, duration and a public playback entry", async () => {
  window.history.replaceState(null, "", "/movies/movie-1");
  serve((url) => url.pathname === "/api/catalog/movies/movie-1" ? json(movie) : json({}, 404));
  render(<App />);
  expect(await screen.findByRole("heading", { level: 1, name: "远方来信" })).toBeInTheDocument();
  expect(screen.getByRole("img", { name: "远方来信海报" })).toHaveAttribute("src", "/media/poster-1");
  expect(screen.getByText(/90 分钟/)).toBeInTheDocument();
  expect(screen.getByText("家庭")).toBeInTheDocument();
  expect(screen.getByText("一封信，穿越山海。")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "播放电影" })).toHaveAttribute("href", "/movies/movie-1/play");
});

// 验证：海报缺失或加载失败时显示相同的无障碍隐藏占位。
it("shows the same aria-hidden blank poster when artwork is missing or fails", async () => {
  window.history.replaceState(null, "", "/movies/movie-1");
  serve((url) => url.pathname === "/api/catalog/movies/movie-1" ? json({ ...movie, poster_url: null }) : json({}, 404));
  render(<App />);
  await screen.findByRole("heading", { level: 1, name: "远方来信" });
  expect(document.querySelector(".poster-blank")).toHaveAttribute("aria-hidden", "true");
  expect(screen.queryByText("MH")).not.toBeInTheDocument();
  expect(screen.queryByText(/海报不可用/)).not.toBeInTheDocument();
  expect(screen.queryByRole("img")).not.toBeInTheDocument();

  cleanup();
  serve((url) => url.pathname === "/api/catalog/movies/movie-1" ? json(movie) : json({}, 404));
  render(<App />);
  fireEvent.error(await screen.findByRole("img", { name: "远方来信海报" }));
  expect(document.querySelector(".poster-blank")).toHaveAttribute("aria-hidden", "true");
  expect(screen.queryByRole("img")).not.toBeInTheDocument();
});

// 自定义季名用于季切换和标题，季序号仍决定排序。
it("shows the custom season name without changing season order", async () => {
  window.history.replaceState(null, "", "/series/series-1");
  const named = { ...series, seasons: series.seasons.map(season => season.number === 2 ? { ...season, name: "彩蛋" } : season) };
  serve(url => url.pathname === "/api/catalog/series/series-1" ? json(named) : json({}, 404));
  const user = userEvent.setup();
  render(<App />);
  const picker = await screen.findByRole("group", { name: "选择季" });
  expect(within(picker).getAllByRole("button").map(button => button.textContent)).toEqual(["第 1 季", "彩蛋"]);
  await user.click(within(picker).getByRole("button", { name: "彩蛋" }));
  expect(screen.getByRole("heading", { name: "彩蛋" })).toBeInTheDocument();
});

// 验证：按季和集排序、切换季并只使用接口返回的单集名称。
it("orders seasons and episodes, switches season, and uses only API-returned administrator episode names", async () => {
  window.history.replaceState(null, "", "/series/series-1");
  serve((url) => url.pathname === "/api/catalog/series/series-1" ? json(series) : json({}, 404));
  const user = userEvent.setup();
  render(<App />);
  await screen.findByRole("heading", { level: 1, name: "群星之间" });
  const seasons = screen.getAllByRole("button", { name: /第 \d 季/ });
  expect(seasons.map((button) => button.textContent)).toEqual(["第 1 季", "第 2 季"]);
  const episodeList = screen.getByRole("list", { name: "第 1 季单集" });
  expect(episodeList).toHaveClass("episode-list");
  expect(screen.getByRole("link", { name: "第 1 集 · 启程，35 分钟" })).toBeInTheDocument();
  expect(screen.getByText("40 分钟")).toBeInTheDocument();
  expect(screen.queryByText("第一步")).not.toBeInTheDocument();
  expect(screen.getAllByRole("link", { name: /第 \d 集/ }).map((link) => link.querySelector(".episode-name")?.textContent))
    .toEqual(["第 1 集 · 启程", "第 3 集 · 灯塔"]);
  const unavailable = within(episodeList).getByText("第 4 集 · 静默航线（暂无可播放视频）").closest("div");
  expect(unavailable).toHaveClass("episode-card", "is-unavailable");
  expect(within(episodeList).queryByRole("link", { name: /静默航线/ })).not.toBeInTheDocument();
  expect(within(episodeList).getByText("时长未知")).toBeInTheDocument();
  expect(screen.queryByText(/第 2 集/)).not.toBeInTheDocument();
  await user.click(seasons[1]!);
  expect(screen.getByRole("link", { name: "第 1 集 · 归途，30 分钟" })).toHaveAttribute("href", "/series/series-1/play/ep-3");
  expect(screen.queryByRole("link", { name: /启程/ })).not.toBeInTheDocument();
});

// 验证：不同不可访问内容统一显示公开 404 而不泄露服务端状态。
it.each(["missing", "draft", "archived"])("uses the same public 404 for %s without displaying server state", async (id) => {
  window.history.replaceState(null, "", `/movies/${id}`);
  serve(() => json({ error: `private ${id}` }, 404));
  render(<App />);
  expect(await screen.findByRole("heading", { name: "404 · 内容不存在" })).toBeInTheDocument();
  expect(screen.queryByText(/private/)).not.toBeInTheDocument();
  expect(screen.getByRole("link", { name: "返回首页" })).toHaveAttribute("href", "/");
});

// 验证：未知浏览器路径显示相同的 404。
it("shows the same 404 for an unknown browser path", () => {
  window.history.replaceState(null, "", "/not-a-route");
  render(<App />);
  expect(screen.getByRole("heading", { name: "404 · 内容不存在" })).toBeInTheDocument();
});

// 验证：导航至剧集详情后忽略旧电影响应。
it("ignores an old movie response after navigation to series details", async () => {
  window.history.replaceState(null, "", "/movies/movie-1");
  const old = deferred<Response>();
  serve((url) => url.pathname.includes("/movies/") ? old.promise : json(series));
  render(<App />);
  act(() => { window.history.pushState(null, "", "/series/series-1"); window.dispatchEvent(new PopStateEvent("popstate")); });
  await screen.findByRole("heading", { level: 1, name: "群星之间" });
  await act(async () => old.resolve(json(movie)));
  expect(screen.queryByRole("heading", { name: "远方来信" })).not.toBeInTheDocument();
});

// 电影与剧集详情都把豆瓣评分标明来源，并在简介后展示演职人员。
it.each([
  ["/movies/movie-1", movie],
  ["/series/series-1", series],
])("shows the source and credits after the synopsis on %s", async (path, detail) => {
  window.history.replaceState(null, "", path);
  const source = "https://movie.douban.com/subject/1292052/";
  serve((url) => url.pathname === `/api/catalog${path}` ? json({
    ...detail,
    screen_info: { douban_rating: 8.9, douban_url: source, directors: ["甲导演"], writers: ["乙编剧"],
      cast: [{ name: "丙演员", character: "主角" }] },
  }) : json({}, 404));
  render(<App />);
  expect(await screen.findByRole("link", { name: "豆瓣 8.9" })).toHaveAttribute("href", source);
  const credits = screen.getByRole("region", { name: "演职人员" });
  expect(credits).toHaveTextContent("甲导演");
  expect(credits).toHaveTextContent("乙编剧");
  expect(credits).toHaveTextContent("饰 主角");
  expect(screen.getByText(detail.synopsis).compareDocumentPosition(credits) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it("shows a vertical list of five names without photos and reveals the rest on demand", async () => {
  window.history.replaceState(null, "", "/movies/movie-1");
  const cast = Array.from({ length: 20 }, (_, index) => ({ name: `演员 ${index + 1}` }));
  serve((url) => url.pathname === "/api/catalog/movies/movie-1" ? json({
    ...movie,
    screen_info: { cast, credit_photos: { "演员 1": "https://example.com/photo.jpg" } },
  }) : json({}, 404));
  render(<App />);
  const more = await screen.findByRole("button", { name: "显示更多" });
  const list = screen.getByRole("list", { name: "演员名单" });
  expect(list.querySelectorAll(".detail-person")).toHaveLength(5);
  expect(more.closest("li")?.previousElementSibling).toHaveTextContent("演员 5");
  expect(screen.queryByText("演员 6")).not.toBeInTheDocument();
  expect(list.querySelector("img")).toBeNull();
  await userEvent.click(more);
  const collapse = screen.getByRole("button", { name: "收起" });
  expect(list.querySelectorAll(".detail-person")).toHaveLength(20);
  expect(collapse.closest("li")?.previousElementSibling).toHaveTextContent("演员 20");
  await userEvent.click(collapse);
  expect(screen.queryByText("演员 6")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "显示更多" })).toHaveFocus();
});
