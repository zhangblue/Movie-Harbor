import { expect, test, type Locator, type Page } from "@playwright/test";
import type { AgentHistory, AgentReply, AgentSearchCard, AgentSearchResult } from "@movie-harbor/api-client";
import {
  AdminApi, baseURL, createMovieDraftWithMedia, createSeriesDraftWithMedia,
  type Genre, type Movie, type Series,
} from "./helpers";
import { insertAgentSearchFixture } from "./site-agent-search-fixture";

const viewerPassword = "agent-search-viewer-password";
const chatPath = "/api/viewer/agent/chat";
const historyPath = "/api/viewer/agent/history";

// 为两类助手场景准备真实普通用户，浏览器后续请求沿用服务器签发的 Cookie。
async function signInViewer(page: Page, admin: AdminApi, username: string) {
  const viewer = await admin.createUser(username, viewerPassword);
  const response = await page.request.post("/api/viewer/login", {
    headers: { Origin: baseURL }, data: { username: viewer.username, password: viewerPassword },
  });
  expect(response.status()).toBe(200);
  return viewer;
}

// 打开公开站浮窗并等候身份与历史校验完成，然后才允许测试发送。
async function openAgent(page: Page) {
  await page.getByRole("button", { name: "影片助手", exact: true }).press("Enter");
  const dialog = page.getByRole("dialog", { name: "影片助手" });
  await expect(dialog.getByLabel("消息")).toBeEnabled();
  return dialog;
}

// 键盘发送并等待本条消息的响应，用实际请求和响应核对锚点及普通用户身份。
async function sendMessage(page: Page, dialog: Locator, message: string, viewerId: string, anchor?: string) {
  const reply = page.waitForResponse((response) =>
    new URL(response.url()).pathname === chatPath && response.request().method() === "POST",
  );
  await dialog.getByLabel("消息").fill(message);
  await dialog.getByRole("button", { name: "发送" }).press("Enter");
  const response = await reply;
  expect(response.status(), await response.text()).toBe(200);
  expect(response.request().postDataJSON()).toEqual({
    message, ...(anchor ? { search_turn_id: anchor } : {}),
  });
  expect(response.request().headers()["x-mh-agent-viewer-id"]).toBe(viewerId);
  await expect(dialog.getByLabel("消息")).toBeEmpty();
  return await response.json() as AgentReply;
}

// 进入播放页后确认浏览器从真实媒体路径读到可解码元数据。
async function expectVideo(page: Page, path: string, mediaUrl: string) {
  await expect(page).toHaveURL(baseURL + path);
  const video = page.getByTestId("native-video");
  await expect(video).toHaveAttribute("src", mediaUrl);
  await expect.poll(() => video.evaluate((element: HTMLVideoElement) => element.readyState))
    .toBeGreaterThanOrEqual(1);
}

// 验证中文连续筛选的浏览器契约、窄屏键盘操作以及真实电影播放。
test("site agent refines a three-film search and restores it after playback and reload", async ({ page, playwright }) => {
  const admin = await AdminApi.login(playwright);
  try {
    const viewer = await signInViewer(page, admin, "agent-science-fiction-viewer");
    const genres = await admin.get<Genre[]>("/api/admin/genres");
    const genre = genres.find((entry) => entry.name === "科幻")
      ?? await admin.write<Genre>("post", "/api/admin/genres", { name: "科幻" });
    const fixtures = [
      { name: "科幻夹具一号", year: 2024, durationSeconds: 4200, synopsis: "探测船从远处接到信号。" },
      { name: "科幻夹具二号", year: 2022, durationSeconds: 5400, synopsis: "两名工程师修好一台已经停摆的气象机器。" },
      { name: "科幻夹具三号", year: 2020, durationSeconds: 7200, synopsis: "补给站错过最后一次通信。" },
    ];
    const movies: Movie[] = [];
    const cards: AgentSearchCard[] = [];
    for (const { name, year, durationSeconds, synopsis } of fixtures.slice().reverse()) {
      // 逆序发布，让真实片库与固定回复采用相同的最近发布顺序和播放 ID。
      const draft = await createMovieDraftWithMedia(admin, name, {
        synopsis, year, durationSeconds, includePoster: false, genreIds: [genre.id],
      });
      const movie = await admin.write<Movie>("post", `/api/admin/movies/${draft.id}/publish`, { version: draft.version });
      movies.unshift(movie);
      cards.unshift({
        name, year, synopsis, duration_seconds: durationSeconds, is_private: false, poster_url: null,
        genres: [{ id: genre.id, name: genre.name }], playback: { kind: "movie", movie_id: movie.id },
      });
    }

    const start = "找三部两小时以内的科幻电影";
    const refine = "只看 2020 年以后的";
    const detail = "第二部讲什么";
    const initial: Omit<AgentSearchResult, "turn_id"> = {
      summary: "电影 · 全部可见 · 题材 科幻 · 时长最多 120 分钟 · 最近发布",
      page: 1, size: 3, total: 3, has_more: false, cards,
    };
    const refined = {
      ...initial, summary: "电影 · 全部可见 · 题材 科幻 · 至少 2021 年 · 时长最多 120 分钟 · 最近发布",
      total: 2, cards: cards.slice(0, 2),
    };
    let initialTurnId: string | undefined;
    // 仅替换两个明确依赖模型的输入。用归属于该观看账号的夹具轮次连接真实详情、历史和媒体请求。
    await page.route((url) => url.pathname === chatPath, (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      const { message, search_turn_id: anchor } = route.request().postDataJSON();
      const isStart = message === start && anchor === undefined;
      const isRefine = message === refine && initialTurnId !== undefined && anchor === initialTurnId;
      if (!isStart && !isRefine) return route.fallback();
      const id = insertAgentSearchFixture(isStart ? "start" : "refine", viewer.id, genre.id, movies.map(movie => movie.id));
      if (isStart) initialTurnId = id;
      return route.fulfill({
        json: { id, reply: "已更新影片搜索。", search: { ...(isStart ? initial : refined), turn_id: id } } satisfies AgentReply,
      });
    });

    await page.setViewportSize({ width: 320, height: 780 });
    await page.goto("/");
    let dialog = await openAgent(page);
    const current = page.getByRole("region", { name: "当前搜索结果" });
    const first = await sendMessage(page, dialog, start, viewer.id);
    await expect(current.getByRole("heading", { level: 4 })).toHaveText(cards.map((card) => card.name));
    const bounds = (await dialog.boundingBox())!;
    expect(bounds.x).toBeGreaterThanOrEqual(0);
    expect(bounds.x + bounds.width).toBeLessThanOrEqual(320);
    await expect(current.getByText("共 3 部")).toBeVisible();

    const second = await sendMessage(page, dialog, refine, viewer.id, first.id);
    await expect(current.getByRole("heading", { level: 3 })).toHaveText(refined.summary);
    await expect(current.getByRole("heading", { level: 4 })).toHaveText(cards.slice(0, 2).map((card) => card.name));
    await expect(current.getByText("共 2 部")).toBeVisible();
    await expect(current.getByText("电影 · 2022 · 90 分钟 · 科幻", { exact: true })).toBeVisible();

    const firstDetail = await sendMessage(page, dialog, detail, viewer.id, second.id);
    expect(firstDetail.reply).toContain(cards[1].synopsis);
    await expect(dialog.getByRole("log").getByRole("article").last()).toContainText(cards[1].synopsis);
    const movie = movies[1];
    const playLink = current.getByRole("link", { name: `播放${movie.name}` });
    await current.getByRole("link", { name: `查看${movie.name}详情` }).focus();
    await page.keyboard.press("Tab");
    await expect(playLink).toBeFocused();
    await page.keyboard.press("Enter");
    await expectVideo(page, `/movies/${movie.id}/play`, movie.video!.url);

    await page.reload();
    const restored = page.waitForResponse((response) => new URL(response.url()).pathname === historyPath);
    dialog = await openAgent(page);
    const history = await restored;
    expect(new URL(history.url()).searchParams.get("search_turn_id")).toBe(second.id);
    expect(history.headers()["cache-control"]).toBe("private, no-store");
    expect((await history.json() as AgentHistory).active_search?.turn_id).toBe(second.id);
    await expect(current.getByRole("heading", { level: 3 })).toHaveText(refined.summary);
    await expect(current.getByRole("heading", { level: 4 })).toHaveText(cards.slice(0, 2).map((card) => card.name));
    const secondDetail = await sendMessage(page, dialog, detail, viewer.id, second.id);
    expect(secondDetail.id).not.toBe(firstDetail.id);
    expect(secondDetail.reply).toBe(firstDetail.reply);
    await expect(dialog.getByRole("log").getByRole("article").last()).toContainText(cards[1].synopsis);
  } finally {
    await admin.dispose();
  }
});

// 在无模型的隔离服务中验证私密片单、真实数据库锚点和期望的可播放单集。
test("site agent lists private titles locally and reauthorizes movie and series playback", async ({ page, playwright }) => {
  const admin = await AdminApi.login(playwright);
  try {
    const viewer = await signInViewer(page, admin, "agent-private-catalog-viewer");
    const movies: Movie[] = [];
    for (const number of [1, 2, 3, 4, 5, 6]) {
      const name = `私密本地夹具 ${number}`;
      const draft = await createMovieDraftWithMedia(admin, name, {
        synopsis: `私密夹具 ${number} 的当前简介。`, durationSeconds: 1, includePoster: false,
      });
      const privateDraft = await admin.setPrivacy("movies", draft, true);
      movies.push(await admin.write<Movie>("post", `/api/admin/movies/${draft.id}/publish`, { version: privateDraft.version }));
    }
    let series = await createSeriesDraftWithMedia(admin, "私密本地剧集", {
      synopsis: "剧集首集回归夹具。", seasonNumber: 1, episodeNumber: 2, episodeName: "首个可播放单集", durationSeconds: 1,
    });
    series = await admin.setPrivacy("series", series, true);
    const season = series.seasons[0];
    const episode = season.episodes[0];
    const episodesPath = `/api/admin/series/${series.id}/seasons/${season.id}/episodes`;
    // 序号 1 的草稿先于有效单集，卡片必须明确链接到第 2 集。
    series = await admin.write<Series>("post", episodesPath, { version: series.version, number: 1, name: "不可播放草稿" });
    const published = await admin.write<{ series_version: number }>("post", `${episodesPath}/${episode.id}/publish`, {
      version: episode.version, series_version: series.version,
    });
    series = await admin.write<Series>("post", `/api/admin/series/${series.id}/publish`, { version: published.series_version });

    await page.goto("/");
    let dialog = await openAgent(page);
    const current = page.getByRole("region", { name: "当前搜索结果" });
    const detail = "第二部讲什么";
    const noAnchor = await sendMessage(page, dialog, detail, viewer.id);
    expect(noAnchor.search).toBeUndefined();
    await expect(dialog.getByText("请先搜索影片，再翻页或引用搜索结果。")).toBeVisible();

    const first = await sendMessage(page, dialog, "请列出私密影片", viewer.id);
    const anchor = first.id;
    expect(first.search).toMatchObject({ turn_id: anchor, page: 1, size: 5, has_more: true });
    expect(first.reply).not.toContain(movies[5].name);
    expect(first.search!.cards.slice(0, 2)).toMatchObject([
      { name: series.name, is_private: true, playback: { kind: "series", series_id: series.id, episode_id: episode.id } },
      { name: movies[5].name, is_private: true, playback: { kind: "movie", movie_id: movies[5].id } },
    ]);
    await expect(current.getByRole("heading", { level: 4 })).toHaveText(
      [series.name, ...movies.slice(2).reverse().map((movie) => movie.name)],
    );
    const second = await sendMessage(page, dialog, detail, viewer.id, anchor);
    expect(second.search).toBeUndefined();
    await expect(dialog.getByRole("log").getByRole("article").last()).toContainText("私密夹具 6 的当前简介。");

    await page.reload();
    const history = page.waitForResponse((response) => new URL(response.url()).pathname === historyPath);
    dialog = await openAgent(page);
    const restored = await history;
    expect(restored.headers()["cache-control"]).toBe("private, no-store");
    expect(new URL(restored.url()).searchParams.get("search_turn_id")).toBe(anchor);
    expect((await restored.json() as AgentHistory).active_search?.turn_id).toBe(anchor);
    await expect(current.getByRole("heading", { level: 4 })).toHaveCount(5);
    await sendMessage(page, dialog, detail, viewer.id, anchor);
    await expect(dialog.getByRole("log").getByRole("article").last()).toContainText("私密夹具 6 的当前简介。");

    const movie = movies[5];
    const moviePath = `/movies/${movie.id}/play`;
    await current.getByRole("link", { name: `查看${movie.name}详情` }).click();
    await expect(page).toHaveURL(baseURL + `/movies/${movie.id}`);
    await expect(page.getByRole("heading", { level: 1, name: movie.name })).toBeVisible();
    await current.getByRole("link", { name: `播放${movie.name}` }).click();
    await expectVideo(page, moviePath, movie.video!.url);
    const range = await page.request.get(movie.video!.url, { headers: { Range: "bytes=0-1" } });
    expect(range.status()).toBe(206);
    expect(range.headers()["cache-control"]).toContain("no-store");

    await current.getByRole("link", { name: `从第一集播放${series.name}` }).click();
    await expectVideo(page, `/series/${series.id}/play/${episode.id}`, episode.video!.url);
    await expect(page.getByRole("heading", { level: 1, name: "第 2 集 · 首个可播放单集" })).toBeVisible();
    const next = await sendMessage(page, dialog, "看下一页", viewer.id, anchor);
    expect(next.search).toMatchObject({ turn_id: next.id, page: 2, size: 5 });
    expect(next.search!.cards.slice(0, 2).map((card) => card?.name)).toEqual([movies[1].name, movies[0].name]);
    await expect(current.getByText("第 2 批")).toBeVisible();

    // 撤销已使用的真实观看会话后，旧播放链接和媒体地址须重新鉴权。
    await admin.deleteUser(viewer);
    await page.goto(moviePath);
    await expect(page.getByRole("heading", { name: "404 · 内容不存在" })).toBeVisible();
    await expect(page.getByTestId("native-video")).toHaveCount(0);
    expect((await page.request.get(movie.video!.url, { headers: { Range: "bytes=0-1" } })).status()).toBe(404);
  } finally {
    await admin.dispose();
  }
});
