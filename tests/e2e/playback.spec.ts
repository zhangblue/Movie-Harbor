import { expect, test } from "@playwright/test";
import { request as rawRequest } from "node:http";
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
import { AdminApi, baseURL, createMovieDraftWithMedia, createPublishableMovie, createPublishableSeries, createSeriesDraftWithMedia, mediaFileSize, video, type Movie, type Series } from "./helpers";

// 播放已入库的双轨 MP4，确认控制栏选轨、私密访问和媒体删除覆盖真实分段。
test("Artplayer switches alternate HLS audio and preserves the original upload", async ({ page, playwright }) => {
  const admin = await AdminApi.login(playwright);
  try {
    let movie = await createMovieDraftWithMedia(admin, `Multitrack ${Date.now()}`, {
      synopsis: "HLS double audio fixture", durationSeconds: 13, includePoster: false,
    });
    const buffer = readFileSync(resolve(process.env.E2E_RUN_DIR!, "multitrack.mp4"));
    const upload = await admin.upload<{ version: number }>(`/api/admin/media/movies/${movie.id}/video?version=${movie.version}`, {
      name: "multitrack.mp4", mimeType: "video/mp4", buffer,
    });
    movie = await admin.write<Movie>("post", `/api/admin/movies/${movie.id}/publish`, { version: upload.version });
    const original = movie.video!.url;
    const manifest = `${original}.hls-v1/master.m3u8`;
    const segment = `${original}.hls-v1/segment_2_00000.m4s`;
    const cached = `/media/.hls-v1/${original.slice("/media/".length)}/master.m3u8`;
    await page.goto(`/movies/${movie.id}/play`);
    const player = page.getByTestId("native-video");
    await expect.poll(async () => (await page.request.get(manifest)).status()).toBe(200);
    expect(mediaFileSize(cached)).toBeGreaterThan(0);
    expect((await page.request.get(cached)).status()).toBe(404);
    // 两条源音轨分别是立体声和单声道。浏览器切换时收到相同的 AAC 解码配置。
    const configs: string[] = [];
    for (const track of [1, 2]) {
      const init = await page.request.get(`${original}.hls-v1/init_${track}.mp4`);
      expect(init.ok()).toBe(true);
      const config = execFileSync("ffprobe", [
        "-v", "error", "-select_streams", "a", "-show_data",
        "-show_entries", "stream=codec_name,sample_rate,channels,channel_layout,extradata", "-of", "json", "pipe:0",
      ], { input: await init.body(), encoding: "utf8" });
      configs.push(config);
    }
    expect(configs[0]).toContain("extradata");
    expect(configs[1]).toBe(configs[0]);
    const audio = page.getByRole("button", { name: /音轨/ }).first();
    await expect(audio).toBeVisible();
    await expect.poll(() => player.evaluate((element: HTMLVideoElement) => element.paused)).toBe(true);
    await player.evaluate(async (element: HTMLVideoElement) => {
      element.muted = true;
      await element.play();
    });
    await expect.poll(() => player.evaluate((element: HTMLVideoElement) => element.currentTime)).toBeGreaterThan(0.1);
    await player.hover();
    await audio.click();
    const chinese = page.getByRole("button", { name: "中文 · 音轨 2" });
    const changed = page.waitForResponse(response => response.url().includes(`${original}.hls-v1/segment_2_`) && response.ok());
    await chinese.click();
    await changed;
    await expect(audio).toHaveAccessibleName(/当前中文/);
    await expect.poll(() => player.evaluate((element: HTMLVideoElement) => element.currentTime)).toBeGreaterThan(0.1);
    expect(await (await admin.request.get(`/media/download/${original.slice("/media/".length)}`)).body()).toEqual(buffer);

    movie = await admin.setPrivacy("movies", movie, true);
    for (const resource of [original, manifest, segment]) {
      expect((await page.request.get(resource)).status()).toBe(404);
      const permitted = await admin.request.get(resource);
      expect(permitted.status()).toBe(200);
      expect(permitted.headers()["cache-control"]).toContain("no-store");
    }
    const archived = await admin.write<Movie>("post", `/api/admin/movies/${movie.id}/archive`, { version: movie.version });
    await admin.write("delete", `/api/admin/movies/${movie.id}`, { version: archived.version });
    expect(() => mediaFileSize(cached)).toThrow(/No such file/);
  } finally {
    await admin.dispose();
  }
});

// 只含一条具名音轨的原片，控制栏直接显示名称而不切换播放源。
test("shows the single audio track label on the original MP4", async ({ page, playwright }) => {
  const admin = await AdminApi.login(playwright);
  try {
    let movie = await createMovieDraftWithMedia(admin, `Single audio ${Date.now()}`, {
      synopsis: "Named single audio fixture", durationSeconds: 13, includePoster: false,
    });
    const buffer = readFileSync(resolve(process.env.E2E_RUN_DIR!, "single-audio.mp4"));
    const upload = await admin.upload<{ version: number }>(`/api/admin/media/movies/${movie.id}/video?version=${movie.version}`, {
      name: "single-audio.mp4", mimeType: "video/mp4", buffer,
    });
    movie = await admin.write<Movie>("post", `/api/admin/movies/${movie.id}/publish`, { version: upload.version });
    const original = movie.video!.url;
    await page.goto(`/movies/${movie.id}/play`);
    const labels = page.locator(".mh-audio-control");
    await expect(labels.getByText("音轨 · English Commentary", { exact: true })).toBeVisible();
    await expect(labels.getByRole("button")).toHaveCount(0);
    await expect(page.getByTestId("native-video")).toHaveAttribute("src", original);
    expect((await page.request.get(`${original}.hls-v1/master.m3u8`)).status()).toBe(404);
  } finally {
    await admin.dispose();
  }
});

// 验证详情和播放页在窄屏上仍把返回链接排在标题右侧，并保留原有导航目的地。
test("detail and playback place the back link right of the title", async ({ page, playwright }) => {
  const admin = await AdminApi.login(playwright);
  try {
    const movie = await createPublishableMovie(admin, `Back navigation movie ${Date.now()}`);
    const series = await createPublishableSeries(admin, `Back navigation series ${Date.now()}`);
    const episode = series.seasons[0].episodes[0];
    await page.setViewportSize({ width: 320, height: 780 });
    for (const [details, playback, playbackBack] of [
      [`/movies/${movie.id}`, `/movies/${movie.id}/play`, "返回电影详情"],
      [`/series/${series.id}`, `/series/${series.id}/play/${episode.id}`, "返回剧集详情"],
    ]) {
      await page.goto(playback);
      for (const [label, destination] of [[playbackBack, details], ["返回首页", "/"]]) {
        const title = page.getByRole("heading", { level: 1 });
        const back = page.getByRole("link", { name: label, exact: true });
        await expect(back).toHaveCSS("border-radius", "999px");
        const titleBox = (await title.boundingBox())!;
        const backBox = (await back.boundingBox())!;
        expect(backBox.x).toBeGreaterThanOrEqual(titleBox.x + titleBox.width);
        expect(backBox.x + backBox.width).toBeLessThanOrEqual(320);
        await back.click();
        await expect(page).toHaveURL(baseURL + destination);
      }
    }
  } finally {
    await admin.dispose();
  }
});

// 用两个独立浏览器会话验证不同日期的同步记录共用最近观看网格，并能恢复单集播放位置。
test("viewer watch history resumes the synced episode across devices", async ({ browser, playwright }) => {
  const admin = await AdminApi.login(playwright);
  const first = await browser.newContext({ timezoneId: "UTC", extraHTTPHeaders: { Origin: baseURL } });
  const second = await browser.newContext({ timezoneId: "UTC", extraHTTPHeaders: { Origin: baseURL } });
  try {
    const password = "history-viewer-password";
    const user = await admin.createUser(`history-viewer-${Date.now()}`, password);
    const movie = await createPublishableMovie(admin, `History Movie ${Date.now()}`);
    const series = await createPublishableSeries(admin, `History Series ${Date.now()}`);
    // 验证单集继承整剧的私密标记，同时已登录用户仍能加载海报和续播。
    await admin.setPrivacy("series", series, true);
    const episode = series.seasons[0].episodes[0];
    for (const context of [first, second]) {
      expect((await context.request.post(`${baseURL}/api/viewer/login`, { data: { username: user.username, password } })).ok()).toBe(true);
    }
    const session = await (await first.request.get(`${baseURL}/api/viewer/session`)).json();
    const yesterday = new Date(Date.now() - 24 * 60 * 60 * 1000).toISOString();
    expect((await first.request.put(`${baseURL}/api/viewer/progress/movie/${movie.id}`, {
      headers: { "x-csrf-token": session.csrf_token },
      data: { position_seconds: 0.2, duration_seconds: 1, completed: false, updated_at: yesterday },
    })).ok()).toBe(true);
    const path = `/series/${series.id}/play/${episode.id}`;
    const player = await first.newPage();
    await player.goto(baseURL + path);
    const source = player.getByTestId("native-video");
    await expect.poll(() => source.evaluate((video: HTMLVideoElement) => video.readyState)).toBeGreaterThan(0);
    // 真实播放后暂停，使原生播放器向服务端同步一个未完成位置。
    await source.evaluate(async (video: HTMLVideoElement) => {
      video.muted = true;
      await video.play();
      video.currentTime = video.duration / 2;
      video.pause();
    });
    await expect.poll(async () => {
      const result = await (await first.request.get(`${baseURL}/api/viewer/progress`)).json();
      return result.progress.find((item: { id: string }) => item.id === episode.id)?.position_seconds ?? 0;
    }).toBeGreaterThan(0);
    const canonical = await (await first.request.get(`${baseURL}/api/viewer/progress`)).json();
    const saved = canonical.progress.find((item: { id: string }) => item.id === episode.id);
    const percent = Math.floor(saved.position_seconds / saved.duration_seconds * 100);
    const history = await second.newPage();
    // 在播放器加载前捕获实际跳转位置，区分从零开始播放和带进度续播。
    await history.addInitScript(() => {
      document.addEventListener("seeking", (event) => {
        if (event.target instanceof HTMLVideoElement) event.target.dataset.seekPosition = String(event.target.currentTime);
      }, true);
    });
    await history.goto(`${baseURL}/history`);
    const grid = history.getByRole("list", { name: "未播完的影片" });
    await expect(grid.getByRole("button")).toHaveCount(2);
    await expect(grid.getByRole("button").first()).toHaveAccessibleName(new RegExp(series.name));
    await expect(history.getByRole("heading", { level: 2 })).toHaveCount(0);
    const movieEntry = grid.getByRole("button", { name: new RegExp(movie.name) });
    await expect(movieEntry.getByRole("img", { name: `${movie.name}海报` })).toHaveAttribute("src", movie.poster!.url);
    await expect(movieEntry.getByText("已观看 20%", { exact: true })).toBeVisible();
    await expect(movieEntry.locator(".privacy-badge")).toHaveCount(0);
    await expect(movieEntry.locator(".mh-poster-card__frame").getByText(yesterday.slice(0, 10), { exact: true })).toBeVisible();
    const entry = grid.getByRole("button", { name: new RegExp(series.name) });
    const frame = entry.locator(".mh-poster-card__frame");
    const poster = frame.getByRole("img", { name: `${series.name}海报` });
    await expect(poster).toHaveAttribute("src", series.poster!.url);
    await expect.poll(() => poster.evaluate((image: HTMLImageElement) => image.naturalWidth)).toBeGreaterThan(0);
    const progressBadge = frame.getByText(`已观看 ${percent}%`, { exact: true });
    const watchDate = frame.getByText(saved.updated_at.slice(0, 10), { exact: true });
    const privacyBadge = frame.locator(".privacy-badge");
    await expect(privacyBadge).toBeVisible();
    await expect(privacyBadge).toHaveText(/私密$/);
    await expect(progressBadge).toBeVisible();
    await expect(watchDate).toBeVisible();
    // 验证日期在左下、进度在右下，私密标记沿用首页的右上角位置。
    const bounds = (await frame.boundingBox())!;
    const badge = (await progressBadge.boundingBox())!;
    const dateBadge = (await watchDate.boundingBox())!;
    expect(dateBadge.x - bounds.x).toBeCloseTo(9, 0);
    expect(bounds.y + bounds.height - (dateBadge.y + dateBadge.height)).toBeCloseTo(9, 0);
    expect(bounds.x + bounds.width - (badge.x + badge.width)).toBeCloseTo(9, 0);
    expect(bounds.y + bounds.height - (badge.y + badge.height)).toBeCloseTo(9, 0);
    // 窄屏沿用两列，季集与单集名允许换行并保持完整可读。
    await history.setViewportSize({ width: 320, height: 780 });
    const narrowDate = (await watchDate.boundingBox())!;
    const narrowProgress = (await progressBadge.boundingBox())!;
    expect(narrowProgress.x).toBeGreaterThanOrEqual(narrowDate.x + narrowDate.width);
    const narrowPrivacy = (await privacyBadge.boundingBox())!;
    expect(narrowPrivacy.y + narrowPrivacy.height).toBeLessThan(narrowDate.y);
    const detailsFit = await entry.locator(".mh-poster-card__meta").evaluate((label) => label.scrollWidth <= label.clientWidth);
    expect(detailsFit).toBe(true);
    // 用真实 API 查询所属片名，然后清除关键词恢复完整历史。
    await history.getByRole("searchbox", { name: "影片名称" }).fill("history series");
    await expect(grid.getByRole("button")).toHaveCount(1);
    await expect(entry).toBeEnabled();
    await history.getByRole("button", { name: "清除查询" }).click();
    await expect(grid.getByRole("button")).toHaveCount(2);
    await entry.click();
    await expect(history).toHaveURL(baseURL + path + "?resume=1");
    const resumed = history.getByTestId("native-video");
    await expect.poll(async () => {
      const resumedAt = await resumed.evaluate((video: HTMLVideoElement) => Number(video.dataset.seekPosition));
      return Math.abs(resumedAt - saved.position_seconds);
    }).toBeLessThan(0.05);
    // 历史点击只恢复时间，确认视频仍处于暂停状态，再手动开始播放。
    await expect(resumed).toHaveJSProperty("paused", true);
    // 让第二台设备播完并确认服务器收到了完成状态，再验证历史隐藏这一集。
    await resumed.evaluate(async (video: HTMLVideoElement) => {
      if (!video.ended) { video.muted = true; await video.play(); }
    });
    await expect.poll(async () => {
      const result = await (await second.request.get(`${baseURL}/api/viewer/progress`)).json();
      return result.progress.find((item: { id: string }) => item.id === episode.id)?.completed;
    }).toBe(true);
    await history.getByRole("link", { name: "观看历史" }).click();
    await expect(history.getByRole("button", { name: new RegExp(movie.name) })).toBeVisible();
    await expect(entry).toHaveCount(0);
    await history.getByRole("link", { name: "返回首页" }).click();
    await expect(history).toHaveURL(baseURL + "/");
  } finally {
    await first.close();
    await second.close();
    await admin.dispose();
  }
});

// 模拟真实媒体服务短暂失败，页面应解释中文原因，并在人工重载后重新播放。
for (const kind of ["movie", "episode"] as const) {
// 两种内容使用同一恢复机制，浏览器必须验证实际媒体请求而非仅模拟事件。
test(`${kind} player explains a temporary media failure in Chinese and recovers after manual reload`, async ({ page, playwright }) => {
  const api = await AdminApi.login(playwright);
  try {
    let source: string;
    let playbackPath: string;
    if (kind === "movie") {
      const movie = await createPublishableMovie(api, `Recoverable Movie ${Date.now()}`);
      source = movie.video!.url; playbackPath = `/movies/${movie.id}/play`;
    } else {
      const series = await createPublishableSeries(api, `Recoverable Series ${Date.now()}`);
      const episode = series.seasons[0].episodes[0];
      source = episode.video!.url; playbackPath = `/series/${series.id}/play/${episode.id}`;
    }
    let failing = true;
    // 同时控制原生视频请求和只读 HEAD 探测，避免把服务器失败伪装成格式问题。
    await page.route(`**${source}`, route => failing ? route.fulfill({ status: 503, body: "" }) : route.continue());
    await page.goto(playbackPath);
    await expect(page.getByRole("alert")).toHaveText("视频服务暂时不可用，请稍后重试。");
    failing = false;
    await page.getByRole("button", { name: "重新加载视频" }).click();
    await expect(page.getByRole("status")).toHaveText("视频已重新加载，点击播放继续。");
    const element = page.getByTestId("native-video");
    expect(await element.evaluate((video: HTMLVideoElement) => video.paused)).toBe(true);
    // 用户手动播放后验证真实时间推进，不能只检查提示是否变化。
    await element.evaluate(async (video: HTMLVideoElement) => { video.muted = true; await video.play(); });
    await expect.poll(() => element.evaluate((video: HTMLVideoElement) => video.currentTime)).toBeGreaterThan(0);
  } finally { await api.dispose(); }
});
}

// 不可访问的视频不显示是否私密、已归档或真实丢失，保留安全的中文原因。
test("player shows a safe Chinese reason when a published video becomes unavailable", async ({ page, playwright }) => {
  const api = await AdminApi.login(playwright);
  try {
    const movie = await createPublishableMovie(api, `Unavailable Movie ${Date.now()}`);
    await page.route(`**${movie.video!.url}`, route => route.fulfill({ status: 404, body: "" }));
    await page.goto(`/movies/${movie.id}/play`);
    await expect(page.getByRole("alert")).toHaveText("视频不存在或暂时无法访问，请返回详情确认。");
    await expect(page.getByRole("button", { name: "重新加载视频" })).toBeEnabled();
  } finally { await api.dispose(); }
});

// 验证媒体分段请求和公开播放器使用的媒体地址。
test("media supports byte ranges and the public player uses the media URL", async ({ page, playwright, request }) => {
  expect((await request.get("/media/.incoming/e2e-private-sentinel")).status()).toBe(404);
  expect((await request.get("/media/.quarantine/e2e-private-sentinel")).status()).toBe(404);
  const api = await AdminApi.login(playwright);
  const movie = await createPublishableMovie(api, `Range Movie ${Date.now()}`);
  const details = await request.get(`/api/catalog/movies/${movie.id}`);
  const body = await details.json();
  const range = await request.get(body.video_url, { headers: { Range: "bytes=0-31" } });
  expect(range.status()).toBe(206);
  expect(range.headers()["content-range"]).toMatch(/^bytes 0-31\/\d+$/);
  expect((await range.body()).byteLength).toBe(32);
  await page.goto(`/movies/${movie.id}/play`);
  const video = page.getByTestId("native-video");
  await expect(video).toHaveAttribute("src", body.video_url);
  await expect(page.getByRole("status")).toHaveText("视频已可以播放");
  // 在浏览器中静音后主动播放，避免自动播放限制影响实际播放进度验证。
  await video.evaluate(async (element: HTMLVideoElement) => {
    element.muted = true;
    await element.play();
  });
  // 播放推进是异步的，轮询时间而不是只检查播放器是否渲染。
  await expect.poll(() => video.evaluate((element: HTMLVideoElement) => element.currentTime)).toBeGreaterThan(0);
  await api.dispose();
});

// 验证海报、电影与单集的分段授权随生命周期和退出登录变化。
test("media authorization applies to posters, movie and episode ranges, lifecycle and logout", async ({ playwright, request }) => {
  const api = await AdminApi.login(playwright);
  const username = `media-viewer-${Date.now()}`;
  await api.write("post", "/api/admin/users", { username, password: "media-viewer-password" });
  const viewer = await playwright.request.newContext({ baseURL, extraHTTPHeaders: { Origin: baseURL } });
  try {
    let movie = await createPublishableMovie(api, `Protected Movie ${Date.now()}`);
    let series = await createSeriesDraftWithMedia(api, `Protected Series ${Date.now()}`, {
      synopsis: "media authorization", seasonNumber: 1, episodeNumber: 1, episodeName: "Published", durationSeconds: 1,
    });
    const season = series.seasons[0];
    const episode = season.episodes[0];
    const episodesPath = `/api/admin/series/${series.id}/seasons/${season.id}/episodes`;
    const published = await api.write<{ series_version: number }>("post", `${episodesPath}/${episode.id}/publish`, { version: episode.version });
    series = await api.write<Series>("post", `/api/admin/series/${series.id}/publish`, { version: published.series_version });
    series = await api.write<Series>("post", episodesPath, { version: series.version, number: 2, name: "Draft" });
    const draftEpisode = series.seasons[0].episodes.find((item) => item.number === 2)!;
    await api.upload(`/api/admin/media/episodes/${draftEpisode.id}/video?version=${draftEpisode.version}`, video());
    series = await api.get<Series>(`/api/admin/series/${series.id}`);
    const draft = await createMovieDraftWithMedia(api, `Draft Media ${Date.now()}`, { synopsis: "draft", durationSeconds: 1 });
    const publishedUrls = [movie.poster!.url, movie.video!.url, series.poster!.url, episode.video!.url];
    const draftUrls = [draft.poster!.url, draft.video!.url, series.seasons[0].episodes.find((item) => item.number === 2)!.video!.url];
    for (const url of publishedUrls) expect((await request.get(url)).status()).toBe(200);
    for (const url of draftUrls) {
      expect((await request.get(url)).status()).toBe(404);
      expect((await api.request.get(url)).status()).toBe(200);
    }
    movie = await api.write<Movie>("put", `/api/admin/movies/${movie.id}/privacy`, { version: movie.version, is_private: true });
    series = await api.write<Series>("put", `/api/admin/series/${series.id}/privacy`, { version: series.version, is_private: true });
    expect((await request.get(`/api/catalog/series/${series.id}`)).status()).toBe(404);
    expect((await (await request.get(`/api/catalog?q=${encodeURIComponent(series.name)}`)).json()).items).toEqual([]);
    for (const url of publishedUrls) {
      const denied = await request.get(url, { headers: { Range: "bytes=0-1" } });
      expect(denied.status()).toBe(404);
      expect(denied.headers()["cache-control"]).toBe("private, no-store");
      expect((await api.request.get(url)).status()).toBe(200);
    }
    expect((await viewer.post("/api/viewer/login", { data: { username, password: "media-viewer-password" } })).status()).toBe(200);
    const seriesDetails = await viewer.get(`/api/catalog/series/${series.id}`);
    expect(seriesDetails.status()).toBe(200);
    const visibleSeries = await seriesDetails.json();
    expect(visibleSeries.is_private).toBe(true);
    expect(visibleSeries.seasons.flatMap((item: { episodes: Array<{ id: string }> }) => item.episodes).map((item: { id: string }) => item.id)).toEqual([episode.id]);
    for (const url of publishedUrls) {
      const response = await viewer.get(url);
      expect(response.status()).toBe(200);
      expect(response.headers()["cache-control"]).toBe("private, no-store");
    }
    for (const url of draftUrls) expect((await viewer.get(url)).status()).toBe(404);
    for (const url of [movie.video!.url, episode.video!.url]) {
      const range = await viewer.get(url, { headers: { Range: "bytes=0-1" } });
      expect(range.status()).toBe(206);
      expect(range.headers()["content-range"]).toMatch(/^bytes 0-1\/\d+$/);
      expect(await range.body()).toEqual(video().buffer.subarray(0, 2));
      expect((await viewer.head(url)).status()).toBe(200);
      const full = await viewer.get(url);
      expect((await request.get(url, { headers: { "If-None-Match": full.headers().etag } })).status()).toBe(404);
    }
    const oldCookies = (await viewer.storageState()).cookies.map((cookie) => `${cookie.name}=${cookie.value}`).join("; ");
    const session = await (await viewer.get("/api/viewer/session")).json();
    expect((await viewer.post("/api/viewer/logout", { headers: { "X-CSRF-Token": session.csrf_token } })).status()).toBe(204);
    for (const url of publishedUrls) {
      expect((await viewer.get(url)).status()).toBe(404);
      expect((await request.get(url, { headers: { Cookie: oldCookies } })).status()).toBe(404);
    }
    // 归档父级后重新登录普通用户，验证已发布媒体及子集立即不可见，同时保留管理员预览权限。
    movie = await api.write<Movie>("post", `/api/admin/movies/${movie.id}/archive`, { version: movie.version });
    series = await api.write<Series>("post", `/api/admin/series/${series.id}/archive`, { version: series.version });
    await viewer.post("/api/viewer/login", { data: { username, password: "media-viewer-password" } });
    for (const url of publishedUrls) {
      expect((await viewer.get(url)).status()).toBe(404);
      expect((await api.request.get(url)).status()).toBe(200);
    }
  } finally { await viewer.dispose(); await api.dispose(); }
});

// 验证 Caddy 拒绝不安全原始路径和外部授权探测请求。
test("Caddy rejects unsafe original paths and external authorization probes", async ({ playwright, request }) => {
  const api = await AdminApi.login(playwright);
  try {
    const movie = await createPublishableMovie(api, `Canonical Media ${Date.now()}`);
    const url = movie.video!.url;
    expect((await request.get(`${url}?download=1`)).status()).toBe(200);
    for (const path of [
      "/api/media/authorize", "/media", "/media/", "/media/.incoming/e2e-private-sentinel",
      "/media/.quarantine/e2e-private-sentinel", url.replace("/video/", "/video//"),
      url.replace("/video/", "/video/../video/"), url.replace("/video/", "/%76ideo/"),
      url.replace("/video/", "/video%2f"), url.replace("/video/", "/video/%2e%2e/video/"),
      url.replace("/video/", "/video/%252e%252e/video/"), `${url}/extra`,
      "/media/video/aa/aa000000000000000000000000000000.mp4",
    ]) {
      // 使用原始请求路径，避免客户端先规范化穿越片段，确保断言检查 Caddy 对原始输入的拒绝。
      // 等待原始路径请求结束，供验证代理不会接受伪造授权头。
      const status = await new Promise<number | undefined>((resolve, reject) => {
        // 发送原始路径及伪造代理头，检查服务端是否拒绝绕过授权。
        const req = rawRequest(baseURL, { path, headers: { "X-Forwarded-Uri": url, "X-Movie-Harbor-Proxy-Token": "forged" } }, (response) => {
          // 消费代理响应并在结束时返回状态码，供不安全路径断言使用。
          response.resume(); response.on("end", () => resolve(response.statusCode));
        });
        // 网络请求失败即拒绝测试，并在发送后等待响应。
        req.on("error", reject); req.end();
      });
      expect(status, path).toBe(404);
    }
  } finally { await api.dispose(); }
});

// 用正式播放器与 Caddy 验证默认字幕、切集后的轨道和仅管理员可用的附件下载。
test("WebVTT tracks load in the player and admin media downloads use attachment ranges", async ({ browser, page, playwright, request }) => {
  const admin = await AdminApi.login(playwright);
  const adminBrowser = await browser.newContext({ storageState: await admin.request.storageState() });
  const subtitle = {
    name: "沿海字幕.vtt",
    mimeType: "text/vtt",
    buffer: Buffer.from("WEBVTT\n\n00:00:00.000 --> 00:00:00.300\n沿海来信\n"),
  };
  try {
    const movie = await createMovieDraftWithMedia(admin, `Subtitled movie ${Date.now()}`, { synopsis: "Subtitle test", durationSeconds: 1 });
    const editor = await adminBrowser.newPage();
    await editor.goto(baseURL + "/admin/");
    await editor.getByLabel("名称", { exact: true }).fill(movie.name);
    await editor.getByRole("button", { name: "查询", exact: true }).click();
    await editor.getByRole("row", { name: new RegExp(movie.name) }).getByRole("button", { name: "编辑", exact: true }).click();
    await editor.getByLabel("字幕文件").setInputFiles({ ...subtitle, name: "unsupported.srt" });
    await expect(editor.getByRole("button", { name: "发布", exact: true })).toBeDisabled();
    await editor.getByRole("button", { name: "取消选择" }).click();
    await expect(editor.getByRole("button", { name: "发布", exact: true })).toBeEnabled();
    await editor.getByLabel("字幕文件").setInputFiles(subtitle);
    await editor.getByRole("button", { name: "保存草稿" }).click();
    await expect(editor.getByText(`已保存字幕：${subtitle.name}`)).toBeVisible();
    const draft = await admin.get<Movie & { subtitle: { url: string } }>(`/api/admin/movies/${movie.id}`);
    expect(draft.video?.id).toBe(movie.video?.id);
    expect((await request.get(draft.subtitle.url)).status()).toBe(404);
    await admin.write("post", `/api/admin/movies/${movie.id}/publish`, { version: draft.version });

    await page.goto(`/movies/${movie.id}/play`);
    await expect.poll(() => page.getByTestId("native-video").evaluate((video: HTMLVideoElement) => {
      const track = video.textTracks[0];
      return track?.mode === "showing" ? (track.cues?.[0] as VTTCue | undefined)?.text : undefined;
    })).toBe("沿海来信");
    await expect(page.locator("video track")).toHaveAttribute("src", draft.subtitle.url);
    const subtitleResponse = await request.get(draft.subtitle.url);
    expect(subtitleResponse.headers()["content-type"]).toMatch(/^text\/vtt(?:;|$)/i);
    expect(await subtitleResponse.body()).toEqual(subtitle.buffer);
    // 字幕暂时不可用时，原生视频仍能准备播放且保持暂停。
    await page.route("**" + draft.subtitle.url, (route) => route.fulfill({ status: 404 }));
    await page.reload();
    await expect.poll(() => page.getByTestId("native-video").evaluate((element: HTMLVideoElement) =>
      [element.readyState > 0, element.paused, element.error === null])).toEqual([true, true, true]);
    await page.unroute("**" + draft.subtitle.url);

    const download = draft.video!.url.replace("/media/", "/media/download/");
    const subtitleDownload = draft.subtitle.url.replace("/media/", "/media/download/");
    await expect(editor.getByRole("link", { name: "下载视频" })).toHaveAttribute("href", download);
    await expect(editor.getByRole("link", { name: "下载字幕" })).toHaveAttribute("href", subtitleDownload);
    expect((await request.get(download)).status()).toBe(404);
    const videoRange = await admin.request.get(download, { headers: { Range: "bytes=0-1" } });
    expect(videoRange.status()).toBe(206);
    expect(videoRange.headers()["content-range"]).toMatch(/^bytes 0-1\/\d+$/);
    expect(videoRange.headers()["content-disposition"]).toMatch(/^attachment;.*filename\*=UTF-8''/);
    expect(await videoRange.body()).toEqual(video().buffer.subarray(0, 2));
    const downloaded = await admin.request.get(subtitleDownload, {
      headers: { "X-Movie-Harbor-Download-Disposition": "inline" },
    });
    expect(downloaded.headers()["content-disposition"]).toContain(`filename*=UTF-8''${encodeURIComponent(subtitle.name)}`);
    expect(await downloaded.body()).toEqual(subtitle.buffer);

    let series = await createSeriesDraftWithMedia(admin, `Subtitled series ${Date.now()}`, {
      synopsis: "Subtitle test", seasonNumber: 1, episodeNumber: 1, episodeName: "First", durationSeconds: 1,
    });
    const season = series.seasons[0];
    const first = season.episodes[0];
    const episodesPath = `/api/admin/series/${series.id}/seasons/${season.id}/episodes`;
    const firstUpload = await admin.upload<{ version: number; series_version: number }>(
      `/api/admin/media/episodes/${first.id}/subtitle?version=${first.version}&series_version=${series.version}`, subtitle,
    );
    const firstPublished = await admin.write<{ series_version: number }>("post", `${episodesPath}/${first.id}/publish`, {
      version: firstUpload.version, series_version: firstUpload.series_version,
    });
    series = await admin.write<Series>("post", `/api/admin/series/${series.id}/publish`, { version: firstPublished.series_version });
    series = await admin.write<Series>("post", episodesPath, { version: series.version, number: 2, name: "Second" });
    const second = series.seasons[0].episodes[1];
    const secondUpdated = await admin.write<{ episode: { version: number }; series_version: number }>("patch", `${episodesPath}/${second.id}`, {
      version: second.version, series_version: series.version, duration_seconds: 1,
    });
    const secondUploaded = await admin.upload<{ version: number; series_version: number }>(
      `/api/admin/media/episodes/${second.id}/video?version=${secondUpdated.episode.version}&series_version=${secondUpdated.series_version}`, video(),
    );
    await admin.write("post", `${episodesPath}/${second.id}/publish`, {
      version: secondUploaded.version, series_version: secondUploaded.series_version,
    });
    await page.goto(`/series/${series.id}/play/${first.id}`);
    await expect(page.locator("video track")).toHaveCount(1);
    const firstTrack = (await page.locator("video track").getAttribute("src"))!;
    const episodeDownload = first.video!.url.replace("/media/", "/media/download/");
    expect((await admin.request.head(episodeDownload)).headers()["content-disposition"]).toMatch(/^attachment;/);
    expect((await request.get(episodeDownload)).status()).toBe(404);
    // 同页切集使用新的视频轨道，原来的字幕不再挂载。
    await page.getByRole("button", { name: /^下一集/ }).click();
    await expect(page).toHaveURL(new RegExp(second.id + "$"));
    await expect(page.locator("video track")).toHaveCount(0);

    series = await admin.get<Series>(`/api/admin/series/${series.id}`);
    await admin.setPrivacy("series", series, true);
    expect((await request.get(firstTrack)).status()).toBe(404);
    const viewerPassword = "subtitle-viewer-password";
    const viewer = await admin.createUser(`subtitle-viewer-${Date.now()}`, viewerPassword);
    expect((await page.request.post("/api/viewer/login", {
      headers: { Origin: baseURL }, data: { username: viewer.username, password: viewerPassword },
    })).status()).toBe(200);
    expect((await page.request.get(firstTrack)).status()).toBe(200);
    expect((await page.request.get(episodeDownload)).status()).toBe(404);
    const viewerSession = await (await page.request.get("/api/viewer/session")).json();
    await page.request.post("/api/viewer/logout", {
      headers: { Origin: baseURL, "X-CSRF-Token": viewerSession.csrf_token },
    });
    expect((await page.request.get(firstTrack)).status()).toBe(404);
  } finally {
    await adminBrowser.close();
    await admin.dispose();
  }
});

// 验证 SSA 和 ASS 的中文样式通过真实 Worker 和 WASM 渲染，且下载原始文件。
for (const format of ["ssa", "ass"] as const) {
  test(`${format.toUpperCase()} subtitles render styled Chinese text on the existing player`, async ({ page, playwright, request }) => {
    const admin = await AdminApi.login(playwright);
    // 两种脚本用各自的原生样式字段设置同一种绿色，供截图核对。
    const ssa = format === "ssa";
    const styles = ssa ? `[V4 Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding
Style: Default,Noto Sans SC,40,65280,65535,0,0,0,0,1,1,0,2,10,10,25,0,1` : `[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Noto Sans SC,40,&H0000FF00,&H0000FFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1,0,2,10,10,25,1`;
    const source = `[Script Info]
ScriptType: ${ssa ? "v4.00" : "v4.00+"}
PlayResX: 320
PlayResY: 320

${styles}

[Events]
Format: ${ssa ? "Marked" : "Layer"}, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: ${ssa ? "Marked=0" : "0"},0:00:00.00,0:00:00.38,Default,,0,0,0,,中文字幕
`;
    const subtitle = {
      name: `中文样式.${format}`,
      mimeType: `text/x-${format}`,
      buffer: Buffer.from(source),
    };
    try {
      const movie = await createMovieDraftWithMedia(admin, `${format} styled movie ${Date.now()}`, { synopsis: "Styled subtitles", durationSeconds: 1 });
      const upload = await admin.upload<{ version: number; mime_type: string }>(
        `/api/admin/media/movies/${movie.id}/subtitle?version=${movie.version}`, subtitle,
      );
      expect(upload.mime_type).toBe(subtitle.mimeType);
      const draft = await admin.get<Movie & { subtitle: { url: string } }>(`/api/admin/movies/${movie.id}`);
      expect((await request.get(draft.subtitle.url)).status()).toBe(404);
      const download = await admin.request.get(draft.subtitle.url.replace("/media/", "/media/download/"));
      expect(download.headers()["content-type"]?.split(";")[0]).toBe(subtitle.mimeType);
      expect(await download.body()).toEqual(subtitle.buffer);
      await admin.write("post", `/api/admin/movies/${movie.id}/publish`, { version: upload.version });

      await page.goto(`/movies/${movie.id}/play`);
      const player = page.getByTestId("native-video");
      await expect(page.getByRole("button", { name: "隐藏字幕" })).toBeVisible();
      await expect(player.locator("track")).toHaveCount(0);
      const original = await request.get(draft.subtitle.url);
      expect(original.headers()["content-type"]).toBe(`${subtitle.mimeType}; charset=utf-8`);
      expect(await original.body()).toEqual(subtitle.buffer);
      await player.evaluate(async (element: HTMLVideoElement) => {
        element.muted = true;
        element.loop = true;
        await element.play();
      });
      const overlay = page.locator(".ssa-overlay canvas");
      await expect(overlay).toBeAttached();
      await expect.poll(async () => {
        const screenshot = (await player.screenshot()).toString("base64");
        return page.evaluate(async (encoded) => {
          // 从播放器截图找样式指定的绿色文字，证明画布渲染了字幕而非仅创建 Worker。
          const png = await (await fetch(`data:image/png;base64,${encoded}`)).blob();
          const bitmap = await createImageBitmap(png);
          const sampling = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!;
          sampling.drawImage(bitmap, 0, 0);
          const { data } = sampling.getImageData(0, 0, bitmap.width, bitmap.height);
          for (let i = 0; i < data.length; i += 4) {
            if (data[i + 1] > 170 && data[i] < 75 && data[i + 2] < 75) return true;
          }
          return false;
        }, screenshot);
      }, { timeout: 15000 }).toBe(true);
      await page.getByRole("button", { name: "隐藏字幕" }).click();
      await expect(overlay).toHaveCount(0);
      await expect(page.locator(".art-video-player")).toBeVisible();
    } finally {
      await admin.dispose();
    }
  });
}
