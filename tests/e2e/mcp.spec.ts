import { expect, test } from "@playwright/test";
import { Client } from "@modelcontextprotocol/client";
import { StdioClientTransport } from "@modelcontextprotocol/client/stdio";
import { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { isAbsolute, relative, resolve } from "node:path";
import { AdminApi, ViewerApi, baseURL, type Movie } from "./helpers";

// 描述 MCP 结构化结果允许的 JSON 原始值，供结果类型使用。
type JsonPrimitive = string | number | boolean | null;
// 递归描述 MCP 结果中的 JSON 值，供工具参数和断言使用。
type JsonValue = JsonPrimitive | JsonValue[] | { [key: string]: JsonValue };
// 描述 MCP 结构化结果对象，供工具调用辅助函数使用。
type Structured = Record<string, JsonValue>;

const runDir = process.env.E2E_RUN_DIR;
const configPath = process.env.E2E_MCP_CONFIG;
const rawKey = process.env.E2E_MCP_RAW_KEY;
if (!runDir || !configPath || !rawKey) throw new Error("MCP E2E requires isolated runner configuration");

const workspaceRoot = process.cwd();
const canonicalRunDir = realpathSync(runDir);
const mcpRoot = resolve(workspaceRoot, "mcp");
const python = resolve(mcpRoot, ".venv/bin/python");
const posterPath = resolve(runDir, "mcp-poster.png");
const compatibleVideoPath = resolve(runDir, "sample.mp4");
const incompatibleVideoPath = resolve(runDir, "mcp-incompatible.mkv");
const isolatedDirectories = {
  HOME: resolve(runDir, "mcp-home"),
  TMPDIR: resolve(runDir, "mcp-tmp"),
  CODEX_HOME: resolve(runDir, "mcp-codex-home"),
  XDG_CONFIG_HOME: resolve(runDir, "mcp-xdg-config"),
  XDG_CACHE_HOME: resolve(runDir, "mcp-xdg-cache"),
  XDG_DATA_HOME: resolve(runDir, "mcp-xdg-data"),
  XDG_STATE_HOME: resolve(runDir, "mcp-xdg-state"),
} as const;
for (const directory of Object.values(isolatedDirectories)) mkdirSync(directory, { recursive: true, mode: 0o700 });
const childEnvironment: Record<string, string> = {
  PATH: process.env.PATH ?? "",
  ...isolatedDirectories,
  MOVIE_HARBOR_MCP_CONFIG: configPath,
};
const isolatedEnvironmentVariables = ["HOME", "TMPDIR", "CODEX_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] as const;
// 预计算测试媒体的多种编码，供检查 MCP 输出未泄漏完整媒体字节。
const mediaFixtureRepresentations = [compatibleVideoPath, incompatibleVideoPath].flatMap(path => {
  const bytes = readFileSync(path);
  return [bytes.toString("base64"), bytes.toString("hex"), JSON.stringify(bytes), JSON.stringify([...bytes])];
});

// 启动 MCP 前检查实际路径位于本次隔离目录中。
function isInsideRunDir(path: string): boolean {
  const pathFromRun = relative(canonicalRunDir, realpathSync(path));
  return pathFromRun !== "" && !pathFromRun.startsWith("..") && !isAbsolute(pathFromRun);
}

test.describe.configure({ mode: "serial" });
test.setTimeout(180_000);

let client: Client;
let transport: StdioClientTransport;
const observedResults: Array<Awaited<ReturnType<Client["callTool"]>>> = [];

// 检查工具结果不泄漏密钥、媒体或内部路径，并限制响应大小。
function assertSafeResult(value: object, requireBoundedResult = true): void {
  const encoded = JSON.stringify(value);
  expect(encoded.includes("local_path"), "MCP result exposed local_path").toBe(false);
  expect(encoded.includes(rawKey), "MCP result exposed the raw key").toBe(false);
  for (const representation of mediaFixtureRepresentations) {
    expect(encoded.includes(representation), "MCP result exposed a complete media fixture representation").toBe(false);
  }
  if (requireBoundedResult) expect(encoded.length).toBeLessThan(32 * 1024);
}

// 调用 MCP 工具并断言成功，同时检查结果的敏感信息。
async function call(name: string, args: Record<string, JsonValue>): Promise<Structured> {
  const result = await client.callTool({ name, arguments: args });
  expect(result.isError, JSON.stringify(result.content)).not.toBe(true);
  observedResults.push(result);
  assertSafeResult(result);
  return result.structuredContent as Structured;
}

// 调用预期失败的 MCP 工具，并检查错误结果不泄漏敏感信息。
async function callError(name: string, args: Record<string, JsonValue>) {
  const result = await client.callTool({ name, arguments: args });
  expect(result.isError).toBe(true);
  observedResults.push(result);
  assertSafeResult(result);
  return result;
}

// 在隔离库预览并确认删除，检查执行回执和影响统计一致。
async function confirmDeletion(target: Structured, name: JsonValue, media: number, drafts: number) {
  const preview = await call("delete_content", target);
  expect(preview).toMatchObject({ deleted: false, name, media_count: media, draft_count: drafts });
  const deleted = await call("delete_content", {
    ...target, confirmed: true, confirmation_name: name, version: preview.version,
  });
  expect(deleted).toMatchObject({ deleted: true, deleted_media_count: media });
}

// 启动 MCP 前验证配置和环境目录隔离，随后建立测试连接。
test.beforeAll(async () => {
  expect(existsSync(python)).toBe(true);
  expect(Object.keys(childEnvironment).sort()).toEqual([...isolatedEnvironmentVariables, "MOVIE_HARBOR_MCP_CONFIG", "PATH"].sort());
  expect(isInsideRunDir(configPath), "MCP config must be isolated inside E2E_RUN_DIR").toBe(true);
  for (const variable of isolatedEnvironmentVariables) {
    expect(isInsideRunDir(childEnvironment[variable] ?? ""), `${variable} must be isolated inside E2E_RUN_DIR`).toBe(true);
    expect(existsSync(childEnvironment[variable] ?? ""), `${variable} directory must exist before MCP startup`).toBe(true);
  }
  client = new Client({ name: "movie-harbor-e2e", version: "1.0.0" });
  transport = new StdioClientTransport({
    command: python,
    args: ["-m", "movie_harbor.server", "--stdio"],
    cwd: mcpRoot,
    env: childEnvironment,
    stderr: "pipe",
  });
  await client.connect(transport);
});

// 测试结束后关闭连接并复查全部结果未泄漏敏感数据。
test.afterAll(async () => {
  await client?.close();
  assertSafeResult(observedResults, false);
});

// 通过真实 STDIO 注册表和后端采样确认维护工具已经上线。
test("MCP exposes the system overview and retires the old publishing tools", async () => {
  const names = (await client.listTools()).tools.map(tool => tool.name);
  for (const retired of ["publish_movie", "publish_episode", "publish_series"]) {
    expect(names).not.toContain(retired);
  }
  const overview = await call("get_system_overview", {});
  expect(overview).toMatchObject({
    sampled_at: expect.any(String),
    counts: { videos: { count: expect.any(Number) } },
    volumes: [{ number: 0, reserve_bytes: 10 * 1024 ** 3 }],
    backup: { status: "unverifiable" },
  });
});

// 验证 MCP 创建、上传并分别发布私密电影和剧集。
test("MCP creates, uploads and independently publishes private movie and series", async ({ request, playwright }) => {
  const prefix = `MCP E2E ${Date.now()}`;
  // 用户提供的字幕夹具位于此次 MCP 的允许目录，上传完成后应仍保留原文件。
  const subtitlePath = resolve(canonicalRunDir, "mcp-subtitle.vtt");
  writeFileSync(subtitlePath, "WEBVTT\n\n00:00:00.000 --> 00:00:00.300\nMCP subtitle\n", { mode: 0o600 });
  // 电影保留 WebVTT 验收，单集用 ASS 验证 MCP 发送内容和返回媒体类型。
  const assPath = resolve(canonicalRunDir, "mcp-episode.ass");
  writeFileSync(assPath, "[Script Info]\nScriptType: v4.00+\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:00.00,0:00:00.30,Default,,0,0,0,,单集字幕\n", { mode: 0o600 });
  const poster = await call("validate_poster", { path: posterPath });
  expect(poster).toMatchObject({ path: posterPath, format: "png", mime_type: "image/png" });
  const inspected = await call("inspect_video", { path: compatibleVideoPath });
  expect(inspected).toMatchObject({ path: compatibleVideoPath, container: "mp4", compatibility: { accepted: true, conversion_required: false } });
  const duration = inspected.duration_seconds as number;
  const durationMinutes = Math.max(1, Math.round(duration / 60));
  const roundedSeconds = durationMinutes * 60;
  expect(duration).toBeGreaterThan(0);

  const listed = await call("list_genres", {});
  expect(Array.isArray(listed.genres)).toBe(true);
  const genre = await call("create_genre", { name: `${prefix} 题材`, confirmed: true });
  const genreId = genre.id as string;

  const stagedMoviePoster = await call("stage_poster", { path: posterPath, confirmed: true });
  const movie = await call("create_movie", {
    name: `${prefix} Movie`, year: 2026, duration_minutes: durationMinutes,
    synopsis: "MCP 验收电影。", visibility: "private", confirmed: true,
    genre_ids: [genreId], staged_poster_token: stagedMoviePoster.staged_poster_token,
  });
  expect(movie).toMatchObject({ status: "draft", next_actions: ["upload_movie_video"] });
  // 在填充槽位前精确定位新建电影，防止误把剧集或已有视频的内容列入上传计划。
  const missingMovies = await call("list_missing_videos", { content_type: "movie" });
  expect(missingMovies.items).toContainEqual(expect.objectContaining({ movie_id: movie.id, version: movie.version }));
  // 两条音轨的声道配置不同，首次上传由 MCP 自动转换且保持原文件。
  const multitrackPath = resolve(canonicalRunDir, "multitrack.mp4");
  const originalMultitrack = readFileSync(multitrackPath);
  const movieUpload = await call("upload_movie_video", {
    movie_id: movie.id, version: movie.version, path: multitrackPath,
  });
  expect(movieUpload).toMatchObject({
    audio_normalized: true, generated_file_deleted: true, next_actions: ["transition_content_lifecycle"],
  });
  expect(readFileSync(multitrackPath)).toEqual(originalMultitrack);
  const movieSubtitle = await call("upload_movie_subtitle", {
    movie_id: movie.id, version: movieUpload.version, path: subtitlePath, confirmed: true,
  });
  expect(movieSubtitle).toMatchObject({ version: Number(movieUpload.version) + 1, mime_type: "text/vtt" });
  const movieBeforePublish = await (await request.get(`/api/catalog/movies/${movie.id}`)).status();
  expect(movieBeforePublish).toBe(404);
  const publishedMovie = await call("transition_content_lifecycle", {
    content_type: "movie", content_id: movie.id, target_status: "published", version: movieSubtitle.version, confirmed: true,
  });
  expect(publishedMovie).toMatchObject({ content_id: movie.id, status: "published", next_actions: [] });

  const seriesName = `${prefix} Series`;
  expect(await call("validate_poster", { path: posterPath })).toMatchObject({ format: "png", mime_type: "image/png" });
  expect(await call("inspect_video", { path: compatibleVideoPath })).toMatchObject({ compatibility: { accepted: true, conversion_required: false } });
  expect(await call("search_series", { name: seriesName })).toMatchObject({ matches: [], next_actions: ["create_series"] });
  const stagedSeriesPoster = await call("stage_poster", { path: posterPath, confirmed: true });
  const series = await call("create_series", {
    name: seriesName, year: 2025, genre_ids: [genreId],
    synopsis: "MCP 验收剧集。", visibility: "private", confirmed: true,
    staged_poster_token: stagedSeriesPoster.staged_poster_token,
  });
  expect(series).toMatchObject({ status: "draft", next_actions: ["create_season"] });
  const season = await call("create_season", { series_id: series.id, version: series.version, number: 1, name: "特别篇", confirmed: true });
  expect(season.name).toBe("特别篇");
  const episode = await call("create_episode", {
    series_id: series.id, season_id: season.season_id, version: season.series_version,
    number: 1, name: "Pilot", duration_seconds: duration, confirmed: true,
  });
  // 单集清单须给出完整归属，使调用方能准确填写后续上传所需的三个标识。
  const missingEpisodes = await call("list_missing_videos", { content_type: "series", page: 1 });
  expect(missingEpisodes.items).toContainEqual(expect.objectContaining({
    series_id: series.id, series_name: seriesName, season_id: season.season_id, season_number: 1,
    episode_id: episode.id, episode_number: 1, episode_name: "Pilot", episode_version: episode.version,
  }));
  const episodeUpload = await call("upload_episode_video", {
    series_id: series.id, season_id: season.season_id, episode_id: episode.id,
    version: episode.version, path: compatibleVideoPath,
  });
  const episodeSubtitle = await call("upload_episode_subtitle", {
    series_id: series.id, season_id: season.season_id, episode_id: episode.id,
    version: episodeUpload.version, series_version: episodeUpload.series_version, path: assPath, confirmed: true,
  });
  expect(episodeSubtitle).toMatchObject({
    version: Number(episodeUpload.version) + 1,
    series_version: Number(episodeUpload.series_version) + 1,
    mime_type: "text/x-ass",
  });
  expect(existsSync(subtitlePath)).toBe(true);
  expect(existsSync(assPath)).toBe(true);
  const admin = await AdminApi.login(playwright);
  try {
    const draftSeries = await admin.get<any>(`/api/admin/series/${series.id}`);
    expect(draftSeries).toMatchObject({ status: "draft", is_private: true, year: 2025 });
    expect(draftSeries.poster).not.toBeNull();
    expect(draftSeries.genres).toEqual(expect.arrayContaining([expect.objectContaining({ id: genreId })]));
    const draftEpisode = draftSeries.seasons[0].episodes[0];
    expect(draftEpisode).toMatchObject({ name: "Pilot", duration_seconds: roundedSeconds, status: "draft" });

    const updatedEpisode = await call("update_episode_metadata", {
      series_id: series.id, season_id: season.season_id, episode_id: episode.id,
      version: episodeSubtitle.version, duration_seconds: 90,
    });
    const updatedSeries = await admin.get<any>(`/api/admin/series/${series.id}`);
    expect(updatedSeries.seasons[0].episodes[0].duration_seconds).toBe(120);

    // 先处理单集并推进父版本，哪怕清单中整剧排在单集前面。
    const batch = await call("batch_publish_content", {
      confirmed: true,
      items: [
        { content_type: "series", content_id: series.id, version: updatedEpisode.series_version },
        { content_type: "episode", series_id: series.id, season_id: season.season_id, content_id: episode.id, version: updatedEpisode.version, series_version: updatedEpisode.series_version },
      ],
    });
    expect(batch.items).toMatchObject([
      { content_id: series.id, outcome: "published", result: { status: "published" } },
      { content_id: episode.id, outcome: "published", result: { status: "published" } },
    ]);

    // 单集已经发布，此时通过 MCP 改季名并从公开详情验证。
    const renamedSeason = await call("set_season_name", {
      series_id: series.id, season_id: season.season_id, version: batch.items[0].result.version, name: "彩蛋", confirmed: true,
    });
    expect(renamedSeason).toMatchObject({ name: "彩蛋" });
    const structure = await call("get_series_structure", { series_id: series.id });
    expect(structure.seasons).toMatchObject([{ id: season.season_id, number: 1, name: "彩蛋" }]);

    const movieDetail = await admin.get<any>(`/api/admin/movies/${movie.id}`);
    expect(movieDetail).toMatchObject({
      name: `${prefix} Movie`, year: 2026, duration_seconds: roundedSeconds,
      status: "published", is_private: true,
    });
    expect(movieDetail.poster).not.toBeNull();
    expect(movieDetail.video).not.toBeNull();
    expect(movieDetail.subtitle).toMatchObject({ id: movieSubtitle.media_id, mime_type: "text/vtt" });
    expect(draftEpisode.subtitle).toMatchObject({ id: episodeSubtitle.media_id, mime_type: "text/x-ass" });
    expect(movieDetail.genres).toEqual(expect.arrayContaining([expect.objectContaining({ id: genreId })]));

    const user = await admin.createUser(`mcp-viewer-${Date.now()}`);
    const viewer = await ViewerApi.login(playwright, user.username);
    try {
      expect((await request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(404);
      expect((await request.get(`/api/catalog/series/${series.id}`)).status()).toBe(404);
      expect((await viewer.request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(200);
      expect((await viewer.request.get(`/api/catalog/series/${series.id}`)).status()).toBe(200);
    } finally { await viewer.dispose(); }

    // 确认两种范围写入后从匿名公开站回读，以检查真实权限与缓存行为。
    const publicMovie = await call("set_content_visibility", {
      content_type: "movie", content_id: movie.id, version: publishedMovie.version, visibility: "public", confirmed: true,
    });
    const publicSeries = await call("set_content_visibility", {
      content_type: "series", content_id: series.id, version: renamedSeason.series_version, visibility: "public", confirmed: true,
    });
    expect(publicMovie.visibility).toBe("public");
    expect(publicSeries.visibility).toBe("public");
    expect((await request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(200);
    expect((await request.get(`/api/catalog/series/${series.id}`)).status()).toBe(200);

    const catalogSeries = await (await request.get(`/api/catalog/series/${series.id}`)).json();
    expect(catalogSeries.seasons).toMatchObject([{ number: 1, name: "彩蛋" }]);

    // 给已发布电影换字幕应自动下线，使用转换后的版本保存并保留草稿。
    const draft = await call("upload_movie_subtitle", {
      movie_id: movie.id, version: publicMovie.version, path: assPath, replace: true, confirmed: true,
    });
    expect(draft).toMatchObject({ version: Number(publicMovie.version) + 3, mime_type: "text/x-ass" });
    const draftDetail = await admin.get<Movie>(`/api/admin/movies/${movie.id}`);
    expect(draftDetail).toMatchObject({
      status: "draft", version: draft.version, subtitle: { id: draft.media_id, mime_type: "text/x-ass" },
    });
    expect(draftDetail.poster).toEqual(movieDetail.poster);
    expect((await request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(404);
    const replacement = await call("set_content_poster", {
      content_type: "movie", content_id: movie.id, version: draft.version, path: posterPath, confirmed: true,
    });
    expect(replacement).toMatchObject({ action: "replaced", content_id: movie.id });
    const replacedDetail = await admin.get<Movie>(`/api/admin/movies/${movie.id}`);
    expect(replacedDetail).toMatchObject({
      version: replacement.version, status: "draft", poster: { id: replacement.media_id }, video: movieDetail.video,
    });
    expect(replacedDetail.poster?.url).not.toBe(draftDetail.poster?.url);

    // 先复核错误确认不能下线，再验证真实电影的海报、视频和字幕全部计入删除。
    const movieTarget = { content_type: "movie", content_id: movie.id };
    const live = await call("transition_content_lifecycle", {
      ...movieTarget, target_status: "published", version: replacement.version, confirmed: true,
    });
    await callError("delete_content", { ...movieTarget, confirmed: true, version: live.version, confirmation_name: "错误" });
    expect((await request.get(`/api/catalog/movies/${movie.id}`)).status()).toBe(200);
    await confirmDeletion(movieTarget, movieDetail.name, 3, 1);
    expect((await admin.request.get(`/api/admin/movies/${movie.id}`)).status()).toBe(404);

    // 删除新增单集不应波及已发布的第一集，随后整季需先自动转换剩余单集。
    const ids = { series_id: series.id, season_id: season.season_id };
    const extra = await call("create_episode", {
      ...ids, version: publicSeries.version, number: 2, name: "Extra", duration_seconds: duration, confirmed: true,
    });
    await confirmDeletion({ ...ids, content_type: "episode", content_id: extra.id }, "Extra", 0, 0);
    await confirmDeletion({ content_type: "season", content_id: season.season_id, series_id: series.id }, "彩蛋", 2, 1);
    const remaining = await admin.get<any>(`/api/admin/series/${series.id}`);
    expect(remaining).toMatchObject({ status: "published", seasons: [] });
    await confirmDeletion({ content_type: "series", content_id: series.id }, seriesName, 1, 1);
    expect((await admin.request.get(`/api/admin/series/${series.id}`)).status()).toBe(404);
    expect(existsSync(assPath)).toBe(true);
  } finally { await admin.dispose(); }
});

// 验证 MCP 仅在确认后转换，并只删除其生成的上传文件。
test("MCP converts only after confirmation and deletes only the generated upload", async () => {
  const prefix = `MCP Convert ${Date.now()}`;
  const incompatible = await call("inspect_video", { path: incompatibleVideoPath });
  expect(incompatible).toMatchObject({ container: "mkv", compatibility: { accepted: false, conversion_required: true } });
  await callError("convert_video", { path: incompatibleVideoPath, confirmed: false });
  expect(existsSync(incompatibleVideoPath)).toBe(true);
  const converted = await call("convert_video", { path: incompatibleVideoPath, confirmed: true });
  const outputPath = converted.output_path as string;
  expect(existsSync(outputPath)).toBe(true);

  const genres = await call("list_genres", {});
  const genreId = (genres.genres as Array<{ id: string }>)[0]!.id;
  const staged = await call("stage_poster", { path: posterPath, confirmed: true });
  const movie = await call("create_movie", {
    name: prefix, year: 2024, duration_minutes: Math.max(1, Math.round((converted.duration_seconds as number) / 60)),
    synopsis: "MCP 转换验收电影。", confirmed: true,
    genre_ids: [genreId], staged_poster_token: staged.staged_poster_token,
  });
  const uploaded = await call("upload_movie_video", { movie_id: movie.id, version: movie.version, path: outputPath, confirmed: true });
  expect(uploaded).toMatchObject({ generated_file_deleted: true, retained_generated_path: null });
  expect(existsSync(outputPath)).toBe(false);
  expect(existsSync(incompatibleVideoPath)).toBe(true);
});

// 验证受限 MCP 密钥拒绝缺失、错误和不允许的管理员访问。
test("restricted MCP key rejects missing, wrong and forbidden administrator access", async ({ request, playwright }) => {
  expect((await request.get("/api/admin/genres")).status()).toBe(401);
  const wrong = await playwright.request.newContext({ baseURL, extraHTTPHeaders: { Authorization: "Bearer mhmcp_wrong-key" } });
  const restricted = await playwright.request.newContext({ baseURL, extraHTTPHeaders: { Authorization: `Bearer ${rawKey}` } });
  try {
    expect((await wrong.get("/api/admin/genres")).status()).toBe(401);
    expect((await restricted.get("/api/admin/users")).status()).toBe(401);
    expect((await restricted.get("/api/admin/genres")).status()).toBe(200);
  } finally { await wrong.dispose(); await restricted.dispose(); }
});
