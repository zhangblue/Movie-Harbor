import { expect, test } from "@playwright/test";
import { request as rawRequest } from "node:http";
import { AdminApi, baseURL, createMovieDraftWithMedia, createPublishableMovie, createPublishableSeries, createSeriesDraftWithMedia, video, type Movie, type Series } from "./helpers";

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
