import { expect, test } from "@playwright/test";
import { AdminApi, ViewerApi, adminName, baseURL, changedPassword, createPublishableMovie, createPublishableSeries, initialPassword, poster, saveState, snapshotMediaFiles, mediaFileExists, uploadedSince, video, type Genre, type Movie, type Series, type ViewerUser } from "./helpers";

// 验证匿名请求不能读取系统事实，管理员页面只展示卷、版本、统计和备份边界。
test("system overview is administrator-only and exposes no operational write actions", async ({ page, request }) => {
  expect((await request.get("/api/admin/system/overview")).status()).toBe(401);

  // 通过真实后台会话进入系统设置，覆盖反向代理、认证、API 与页面的完整只读链路。
  await page.goto("/admin/");
  await page.getByLabel("管理员名称").fill(adminName);
  await page.getByLabel("密码").fill(initialPassword);
  await page.getByRole("button", { name: "登录" }).click();
  await page.getByRole("button", { name: "系统设置", exact: true }).click();

  await expect(page.getByRole("heading", { name: "系统概览" })).toBeVisible();
  await expect(page.getByRole("region", { name: "媒体卷 0" })).toBeVisible();
  await expect(page.getByText(/^版本 /)).toBeVisible();
  await expect(page.getByRole("region", { name: "资源摘要" })).toContainText("电影");
  await expect(page.getByRole("region", { name: "资源摘要" })).toContainText("海报");
  await expect(page.getByRole("region", { name: "备份边界" })).toContainText("备份状态：应用无法验证");
  await expect(page.getByRole("button", { name: /立即备份|恢复|清理|检查更新|迁移|重启/ })).toHaveCount(0);
});

// 验证用户管理保留 Unicode 用户名，改密或删除撤销全部会话。
test("user management preserves Unicode usernames and resets or deletes every viewer session", async ({ page, playwright }) => {
  // 管理 API 会话用于核对浏览器操作结果，并为私密媒体断言准备内容。
  const api = await AdminApi.login(playwright);
  const name = `ui-viewer-${Date.now()}`;
  // U+FEFF is not Unicode White_Space: backend normalization preserves it.
  const username = `\uFEFF${name}\uFEFF`;
  // 通过浏览器单独登录，才能覆盖真实用户管理界面和会话流程。
  await page.goto("/admin/");
  await page.getByLabel("管理员名称").fill(adminName);
  await page.getByLabel("密码").fill(initialPassword);
  await page.getByRole("button", { name: "登录" }).click();
  await page.getByRole("button", { name: "用户管理", exact: true }).click();
  await page.getByRole("button", { name: "＋ 添加用户" }).click();
  await page.getByRole("dialog").getByLabel("用户名").fill(username);
  await page.getByRole("dialog").getByLabel("初始密码").fill("viewer-initial-password");
  await page.getByRole("button", { name: "创建用户", exact: true }).click();
  await expect(page.getByText("用户已添加。", { exact: true })).toBeVisible();
  const users = await api.get<{ items: ViewerUser[] }>(`/api/admin/users?q=${name}`);
  expect(users.items[0].username).toBe(username);
  // 建立两个普通用户会话，验证改密会同时撤销它们。
  const first = await ViewerApi.login(playwright, username);
  const second = await ViewerApi.login(playwright, username);
  try {
    const movie = await api.setPrivacy("movies", await createPublishableMovie(api, `Reset Protected ${Date.now()}`), true);
    await page.getByLabel("搜索用户名").fill(name);
    await page.getByRole("button", { name: "查询", exact: true }).click();
    const row = page.getByRole("row", { name: new RegExp(name) });
    await row.getByRole("button", { name: "修改密码" }).click();
    await expect(page.getByRole("dialog").getByLabel("用户名")).toBeDisabled();
    await page.getByRole("dialog").getByLabel("新密码").fill("viewer-reset-password");
    await page.getByRole("button", { name: "保存新密码" }).click();
    await expect(page.getByText("密码已修改，该用户现有的登录会话已失效。", { exact: true })).toBeVisible();
    for (const client of [first.request, second.request]) {
      expect((await client.get("/api/viewer/session")).status()).toBe(401);
      expect((await client.get(movie.video!.url, { headers: { Range: "bytes=0-1" } })).status()).toBe(404);
    }
    expect((await first.request.post("/api/viewer/login", { data: { username, password: "viewer-initial-password" } })).status()).toBe(401);
    const fresh = await ViewerApi.login(playwright, username, "viewer-reset-password");
    expect((await fresh.request.get(movie.video!.url)).status()).toBe(200);
    await row.getByRole("button", { name: "删除", exact: true }).click();
    await expect(page.getByRole("dialog", { name: "删除用户？" })).toBeVisible();
    expect((await fresh.request.get("/api/viewer/session")).status()).toBe(200);
    await page.getByRole("button", { name: "确认删除" }).click();
    await expect(row).toHaveCount(0);
    expect((await fresh.request.get("/api/viewer/session")).status()).toBe(401);
    expect((await fresh.request.get(movie.video!.url)).status()).toBe(404);
    await fresh.dispose();
    await page.getByRole("button", { name: "内容管理", exact: true }).click();
    await page.getByLabel("名称", { exact: true }).fill(movie.name);
    await page.getByLabel("访问范围", { exact: true }).selectOption("private");
    await page.getByRole("button", { name: "查询", exact: true }).click();
    await page.getByRole("row", { name: new RegExp(movie.name) }).getByRole("button", { name: "设为公开" }).click();
    await expect(page.getByRole("row", { name: new RegExp(movie.name) })).toHaveCount(0);
    expect((await first.request.get(movie.video!.url, { headers: { Range: "bytes=0-1" } })).status()).toBe(206);
    await page.getByLabel("访问范围", { exact: true }).selectOption("public");
    await page.getByRole("button", { name: "查询", exact: true }).click();
    await page.getByRole("row", { name: new RegExp(movie.name) }).getByRole("button", { name: "设为私密" }).click();
    await expect(page.getByRole("row", { name: new RegExp(movie.name) })).toHaveCount(0);
    expect((await first.request.get(movie.video!.url, { headers: { Range: "bytes=0-1" } })).status()).toBe(404);
  } finally { await first.dispose(); await second.dispose(); await api.dispose(); }
});

// 验证当前页混合选择只发送原子批量请求，冲突零写入，并覆盖题材和归档最终效果。
test("admin content bulk actions are atomic across movies and series", async ({ page, playwright, request }) => {
  const api = await AdminApi.login(playwright);
  const marker = `Bulk ${Date.now()}`;
  const genre = await api.write<Genre>("post", "/api/admin/genres", { name: `${marker} Genre` });
  let movie = await createPublishableMovie(api, `${marker} Movie`);
  let series = await createPublishableSeries(api, `${marker} Series`);
  try {
    await page.goto("/admin/");
    await page.getByLabel("管理员名称").fill(adminName);
    await page.getByLabel("密码").fill(initialPassword);
    await page.getByRole("button", { name: "登录" }).click();
    await page.getByLabel("名称", { exact: true }).fill(marker);
    await page.getByRole("button", { name: "查询", exact: true }).click();

    const movieRow = page.getByRole("row", { name: new RegExp(movie.name) });
    const seriesRow = page.getByRole("row", { name: new RegExp(series.name) });
    await movieRow.getByRole("checkbox", { name: `选择${movie.name}` }).check();
    await seriesRow.getByRole("checkbox", { name: `选择${series.name}` }).check();
    await expect(page.getByText("已选择 2 项")).toBeVisible();
    await expect(page.getByRole("button", { name: /批量.*(删除|媒体)/ })).toHaveCount(0);

    // 混合电影和剧集的一次访问范围请求应全部成功，并在刷新后清空当前页选择。
    await page.getByRole("button", { name: "批量设置访问范围" }).click();
    const privacyDialog = page.getByRole("dialog", { name: "批量设置访问范围" });
    await privacyDialog.getByLabel("私密").check();
    await privacyDialog.getByRole("button", { name: "确认设置" }).click();
    await expect(page.getByText("已选择 0 项")).toBeVisible();
    movie = await api.get<Movie>(`/api/admin/movies/${movie.id}`);
    series = await api.get<Series>(`/api/admin/series/${series.id}`);
    expect(movie.is_private).toBe(true);
    expect(series.is_private).toBe(true);

    // 在页面保留旧版本后外部递增电影版本，整批归档必须返回冲突且剧集也保持已发布。
    await movieRow.getByRole("checkbox", { name: `选择${movie.name}` }).check();
    await seriesRow.getByRole("checkbox", { name: `选择${series.name}` }).check();
    movie = await api.setPrivacy("movies", movie, false);
    await page.getByRole("button", { name: "批量归档" }).click();
    const conflictDialog = page.getByRole("dialog", { name: "批量归档内容" });
    await conflictDialog.getByRole("button", { name: "确认归档" }).click();
    await expect(conflictDialog.getByRole("alert")).toContainText("内容版本已变化");
    expect((await api.get<Movie>(`/api/admin/movies/${movie.id}`)).status).toBe("published");
    expect((await api.get<Series>(`/api/admin/series/${series.id}`)).status).toBe("published");
    await conflictDialog.getByRole("button", { name: "取消" }).click();
    // 等待查询响应完成后再选择新行，避免列表 Effect 按约定清空刚勾选的旧 DOM。
    await Promise.all([
      page.waitForResponse((response) => response.url().includes("/api/admin/contents?") && response.request().method() === "GET"),
      page.getByRole("button", { name: "查询", exact: true }).click(),
    ]);

    // 题材批量添加后使用刷新得到的新版本归档，两种内容均从公开目录消失。
    await movieRow.getByRole("checkbox", { name: `选择${movie.name}` }).check();
    await seriesRow.getByRole("checkbox", { name: `选择${series.name}` }).check();
    await page.getByRole("button", { name: "批量调整题材" }).click();
    const genreDialog = page.getByRole("dialog", { name: "批量调整题材" });
    await genreDialog.getByLabel(genre.name).check();
    await genreDialog.getByRole("button", { name: "确认调整题材" }).click();
    await expect(page.getByText("已选择 0 项")).toBeVisible();
    const movieWithGenres = await api.get<Movie & { genres: Genre[] }>(`/api/admin/movies/${movie.id}`);
    const seriesWithGenres = await api.get<Series & { genres: Genre[] }>(`/api/admin/series/${series.id}`);
    expect(movieWithGenres.genres.map((item) => item.id)).toContain(genre.id);
    expect(seriesWithGenres.genres.map((item) => item.id)).toContain(genre.id);

    await movieRow.getByRole("checkbox", { name: `选择${movie.name}` }).check();
    await seriesRow.getByRole("checkbox", { name: `选择${series.name}` }).check();
    await page.getByRole("button", { name: "批量归档" }).click();
    await page.getByRole("dialog", { name: "批量归档内容" }).getByRole("button", { name: "确认归档" }).click();
    await expect(movieRow).toContainText("已归档");
    await expect(seriesRow).toContainText("已归档");
    expect((await request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(404);
    expect((await request.get(`/api/catalog/series/${series.id}`)).status()).toBe(404);
  } finally {
    await api.dispose();
  }
});

// 验证空部署初始化管理员及电影完整生命周期。
test("empty deployment initializes the admin and a movie completes its lifecycle", async ({ page, playwright, request }) => {
  // 通过管理界面登录以覆盖首次部署的认证及后续生命周期操作。
  await page.goto("/admin/");
  await page.getByLabel("管理员名称").fill(adminName);
  await page.getByLabel("密码").fill(initialPassword);
  await page.getByRole("button", { name: "登录" }).click();
  await expect(page.getByRole("heading", { name: "内容管理" })).toBeVisible();

  const genreName = `E2E Genre ${Date.now()}`;
  await page.getByRole("button", { name: "题材配置" }).click();
  await page.getByLabel("题材名称").fill(genreName);
  await page.getByRole("button", { name: "新增题材" }).click();
  await expect(page.getByRole("row", { name: new RegExp(genreName) })).toBeVisible();

  // 单独创建 API 会话，供比较界面写入与后台状态及公开访问结果。
  const api = await AdminApi.login(playwright);
  const genres = await api.get<Array<{ name: string }>>("/api/admin/genres");
  expect(genres.some((genre) => genre.name === genreName)).toBe(true);

  await page.getByRole("button", { name: "内容管理" }).click();
  await page.getByRole("button", { name: "＋ 新建内容" }).click();
  const name = `Lifecycle Movie ${Date.now()}`;
  await page.getByLabel("名称").fill(name);
  const credits = page.locator(".credits-fields");
  await expect(credits).not.toHaveAttribute("open", "");
  await credits.locator("summary").click();
  await credits.getByRole("button", { name: "添加导演" }).click();
  await credits.getByRole("textbox", { name: "导演 1 姓名" }).fill("样例导演");
  await credits.locator("summary").click();
  await page.getByRole("button", { name: "创建草稿" }).click();
  await expect(page.getByRole("heading", { name: "编辑电影草稿" })).toBeVisible();
  await page.getByLabel("年份").fill("2026");
  await page.getByLabel("时长（分钟）").fill("0.02");
  await page.getByLabel("简介").fill(`${name} searchable synopsis`);
  await page.getByLabel("题材").selectOption({ label: genreName });
  // 海报上传前记录文件快照，稍后通过差集确定本次创建的物理文件。
  const beforePoster = snapshotMediaFiles();
  await page.getByLabel("海报文件").setInputFiles(poster);
  await page.getByRole("button", { name: "保存草稿" }).click();
  await expect(page.getByRole("status")).toHaveText("草稿已保存。");
  // 比较上传前后的文件集合，避免把已有媒体误当成本次海报。
  const moviePosterFiles = uploadedSince(beforePoster);
  expect(moviePosterFiles).toHaveLength(1);

  // 视频上传前再次记录快照，将视频与之前上传的海报区分开。
  const beforeVideo = snapshotMediaFiles();
  await page.getByLabel("视频文件").setInputFiles(video());
  await page.getByRole("button", { name: "发布", exact: true }).click();
  await expect(page.getByRole("heading", { name: "查看电影" })).toBeVisible();
  // 记录新增视频文件，供永久删除后验证文件确实消失。
  const movieVideoFiles = uploadedSince(beforeVideo);
  expect(movieVideoFiles).toHaveLength(1);
  let movie = (await api.get<Movie[]>(`/api/admin/movies?name=${encodeURIComponent(name)}`)).find((item) => item.name === name)!;
  const publishedMovie = await request.get(`/api/catalog/movies/${movie.id}`);
  expect(publishedMovie.status()).toBe(200);
  expect((await publishedMovie.json()).screen_info).toMatchObject({
    directors: ["样例导演"],
  });
  await page.getByRole("button", { name: "归档", exact: true }).click();
  await expect(page.getByRole("button", { name: "原样发布" })).toBeVisible();
  expect((await request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(404);
  const hidden = await (await request.get(`/api/catalog?q=${encodeURIComponent(name)}`)).json();
  expect(hidden.items).toHaveLength(0);
  await page.getByRole("button", { name: "原样发布" }).click();
  await expect(page.getByRole("button", { name: "归档", exact: true })).toBeVisible();
  expect((await request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(200);
  await page.getByRole("button", { name: "归档", exact: true }).click();
  await page.getByRole("button", { name: "转为草稿" }).click();
  await expect(page.getByRole("heading", { name: "编辑电影草稿" })).toBeVisible();
  await page.getByRole("button", { name: "永久删除" }).click();
  await page.getByLabel("输入完整内容名称").fill(name);
  await page.getByRole("button", { name: "确认永久删除" }).click();
  await expect(page.getByRole("heading", { name: "内容管理" })).toBeVisible();
  await expect(page.getByText("内容及其媒体文件已删除")).toBeVisible();
  for (const path of [...moviePosterFiles, ...movieVideoFiles]) {
    // 轮询上传文件消失，确认内容删除后物理媒体也被清理。
    await expect.poll(() => mediaFileExists(path)).toBe(false);
  }
  expect((await request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(404);

  await page.getByRole("button", { name: "＋ 新建内容" }).click();
  const noPosterName = `No Poster Movie ${Date.now()}`;
  await page.getByLabel("名称").fill(noPosterName);
  await page.getByRole("button", { name: "创建草稿" }).click();
  await page.getByLabel("时长（分钟）").fill("0.02");
  await page.getByLabel("视频文件").setInputFiles(video());
  await page.getByRole("button", { name: "发布", exact: true }).click();
  await expect(page.getByRole("heading", { name: "查看电影" })).toBeVisible();
  await expect(page.getByRole("img", { name: "当前海报预览" })).toHaveCount(0);
  await page.getByRole("button", { name: "返回列表" }).click();

  const persistent = await createPublishableMovie(api, `Persistent Movie ${Date.now()}`);
  const detail = await (await request.get(`/api/catalog/movies/${persistent.id}`)).json();
  const passwordResponse = await api.request.post("/api/admin/password", {
    data: { current_password: initialPassword, new_password: changedPassword },
    headers: { Origin: baseURL, "X-CSRF-Token": api.csrf },
  });
  expect(passwordResponse.status()).toBe(204);
  saveState({ movieId: persistent.id, videoUrl: detail.video_url });
  await api.dispose();
});
