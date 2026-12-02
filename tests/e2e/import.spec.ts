import { expect, test } from "@playwright/test";
import { spawn } from "node:child_process";
import { copyFile, mkdir, readFile, stat, writeFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { dirname, resolve } from "node:path";
import { AdminApi, adminName, baseURL, initialPassword, poster, mediaFileSize, createMovieDraftWithMedia, createSeriesDraftWithMedia, type Genre, type Movie, type Series } from "./helpers";

// 描述导入后读取的共同元数据，供电影和剧集断言使用。
type Metadata = { synopsis: string; year: number | null; genres: Genre[]; duration_seconds: number | null };
// 描述包含媒体和层级的导入剧集，供导入结果断言使用。
type ImportedSeries = Series & Metadata & { seasons: Array<{ id: string; number: number; episodes: Array<{ id: string; name: string; number: number; status: string; duration_seconds: number | null; video: { local_path: string } | null }> }> };
// 描述导入进度中的内容标识，供续传测试使用。
type Checkpoint = { movies: Record<string, { id: string }>; series: Record<string, { id: string }> };

// 启动导入 CLI 并提供隔离媒体目录，供真实导入和续传测试使用。
function runImport(jsonPath: string, mediaRoot: string) {
  // 等待真实导入子进程启动、输出和退出，失败时向测试报告。
  return new Promise<{ code: number | null; output: string }>((accept, reject) => {
    // 使用真实 CLI 子进程并通过标准输入传密码，才能覆盖进程退出码和完整导入流程。
    const child = spawn(process.execPath, ["tools/import-content.mjs", "--json", jsonPath, "--media-root", mediaRoot, "--target", baseURL, "--admin-name", adminName], { stdio: ["pipe", "pipe", "pipe"] });
    let output = "";
    // 导入子进程超时时强制终止并拒绝，避免跨服务测试无限等待。
    const timer = setTimeout(() => { child.kill("SIGTERM"); reject(new Error("import CLI timed out")); }, 45_000);
    // 收集 CLI 输出，供导入结果与脱敏断言使用。
    child.stdout.on("data", (chunk) => { output += chunk; });
    // 收集 CLI 错误输出，供失败诊断及断言使用。
    child.stderr.on("data", (chunk) => { output += chunk; });
    // 进程启动出错时清理超时并拒绝等待。
    child.once("error", (error) => { clearTimeout(timer); reject(error); });
    // 进程关闭后清理超时并返回退出码和完整输出。
    child.once("close", (code) => { clearTimeout(timer); accept({ code, output }); });
    // 密码管道写入失败时拒绝测试，避免将未登录视为导入结果。
    child.stdin.on("error", reject);
    child.stdin.end(`${initialPassword}\n`);
  });
}

// 验证命令行按草稿导入媒体与层级、续传不重复并跳过冲突。
test("CLI imports media and hierarchy as drafts, resumes without duplicates, and skips conflicts", async ({ playwright }) => {
  test.setTimeout(180_000);
  const runDir = process.env.E2E_RUN_DIR!;
  const prefix = `Import ${randomUUID()}`;
  const sourceDir = resolve(runDir, `import-${randomUUID()}`);
  const mediaRoot = resolve(sourceDir, "media");
  const posterId = randomUUID().replaceAll("-", ""), videoId = randomUUID().replaceAll("-", "");
  const posterKey = `${posterId.slice(0, 2)}/${posterId}.png`;
  const videoKey = `${videoId.slice(0, 2)}/${videoId}.mp4`;
  await mkdir(resolve(mediaRoot, "poster", posterId.slice(0, 2)), { recursive: true });
  await mkdir(resolve(mediaRoot, "video", videoId.slice(0, 2)), { recursive: true });
  await writeFile(resolve(mediaRoot, "poster", posterKey), poster.buffer);
  await copyFile(resolve(runDir, "sample.mp4"), resolve(mediaRoot, "video", videoKey));
  const posterPath = `/media/poster/${posterKey}`;
  const videoPath = `/media/video/${videoKey}`;
  const movieName = `${prefix} Movie`, seriesName = `${prefix} Series`, genreName = `${prefix} Genre`;
  const jsonPath = resolve(sourceDir, "export.json");
  await writeFile(jsonPath, JSON.stringify({
    exported_at: "2026-09-24T00:00:00Z",
    movies: [{ name: movieName, synopsis: "Imported movie", year: 2024, genres: [genreName], poster_path: posterPath, video_path: videoPath, duration_seconds: 123 }],
    series: [{ name: seriesName, synopsis: "Imported series", year: 2025, genres: [genreName], poster_path: posterPath, episodes: [
      { season_number: 2, episode_number: 3, name: "Second season episode", video_path: videoPath, duration_seconds: 367 },
      { season_number: 1, episode_number: 2, name: "First season episode", video_path: videoPath, duration_seconds: 91 },
    ] }],
  }));
  const first = await runImport(jsonPath, mediaRoot);
  expect(first.code, first.output).toBe(0);
  expect(first.output).toContain("completed=2");
  expect(first.output).not.toContain(initialPassword);
  const progressPath = `${jsonPath}.movie-harbor-import-progress.json`;
  const checkpoint = JSON.parse(await readFile(progressPath, "utf8")) as Checkpoint;
  expect((await stat(progressPath)).mode & 0o777).toBe(0o600);
  const api = await AdminApi.login(playwright);
  try {
    const movie = await api.get<Movie & Metadata>(`/api/admin/movies/${checkpoint.movies[movieName].id}`);
    expect(movie).toMatchObject({ name: movieName, synopsis: "Imported movie", year: 2024, duration_seconds: 123, status: "draft", is_private: false });
    expect(movie.genres.map((genre) => genre.name)).toEqual([genreName]);
    expect(movie.poster?.local_path).toMatch(/^\/media\/poster\//);
    expect(movie.video?.local_path).toMatch(/^\/media\/video\//);
    const series = await api.get<ImportedSeries>(`/api/admin/series/${checkpoint.series[seriesName].id}`);
    expect(series).toMatchObject({ name: seriesName, synopsis: "Imported series", year: 2025, status: "draft", is_private: false });
    expect(series.genres.map((genre) => genre.name)).toEqual([genreName]);
    expect(series.poster?.local_path).toMatch(/^\/media\/poster\//);
    expect(series.seasons.map((season) => season.number)).toEqual([1, 2]);
    const episodes = series.seasons.flatMap((season) => season.episodes);
    expect(episodes).toHaveLength(2);
    expect(episodes[0]).toMatchObject({ name: "First season episode", number: 2, duration_seconds: 91, status: "draft" });
    expect(episodes[1]).toMatchObject({ name: "Second season episode", number: 3, duration_seconds: 367, status: "draft" });
    const paths = [movie.poster!.local_path, movie.video!.local_path, series.poster!.local_path, ...episodes.map((episode) => episode.video!.local_path)];
    expect(new Set(paths).size).toBe(5);
    for (const path of paths) expect(mediaFileSize(path)).toBeGreaterThan(0);
    const second = await runImport(jsonPath, mediaRoot);
    expect(second.code, second.output).toBe(0);
    expect(second.output).toContain("completed=0 resumed=0 skipped=0 failed=0");
    expect(await api.get(`/api/admin/movies/${movie.id}`)).toEqual(movie);
    expect(await api.get(`/api/admin/series/${series.id}`)).toEqual(series);
    const copyPath = resolve(sourceDir, "same-source.json");
    await copyFile(jsonPath, copyPath);
    const conflict = await runImport(copyPath, mediaRoot);
    expect(conflict.code, conflict.output).toBe(0);
    expect(conflict.output).toContain(`SKIP movie ${movieName}`);
    expect(conflict.output).toContain(`SKIP series ${seriesName}`);
    expect(conflict.output).toContain("skipped=2 failed=0");
    for (const kind of ["movie", "series"]) {
      const contents = await api.get<{ total: number }>(`/api/admin/contents?kind=${kind}&name=${encodeURIComponent(prefix)}`);
      expect(contents.total).toBe(1);
    }
    expect((await api.get<Genre[]>("/api/admin/genres")).filter((genre) => genre.name === genreName)).toHaveLength(1);
  } finally { await api.dispose(); }
});

// 验证导出与命令行导入保留电影和整剧的公开或私密范围。
test("export and CLI import preserve public and private movies and whole series", async ({ playwright }) => {
  test.setTimeout(180_000);
  const api = await AdminApi.login(playwright);
  const prefix = `Scope roundtrip ${randomUUID()}`;
  const privacy = new Map<string, boolean>();
  try {
    for (const isPrivate of [false, true]) {
      const movie = await createMovieDraftWithMedia(api, `${prefix} Movie ${isPrivate}`, { synopsis: "scope", durationSeconds: 1 });
      const series = await createSeriesDraftWithMedia(api, `${prefix} Series ${isPrivate}`, { synopsis: "scope", seasonNumber: 1, episodeNumber: 1, episodeName: "Inherited", durationSeconds: 1 });
      await api.setPrivacy("movies", movie, isPrivate);
      await api.setPrivacy("series", series, isPrivate);
      privacy.set(`movies:${movie.name}`, isPrivate);
      privacy.set(`series:${series.name}`, isPrivate);
    }
    const exported = await (await api.request.get("/api/admin/contents/export")).json();
    // 描述导出电影或剧集的隐私字段，供往返导入断言使用。
    type ExportItem = { name: string; is_private: boolean; poster_path: string | null; video_path?: string | null; episodes?: Array<{ video_path: string | null }> };
    for (const kind of ["movies", "series"] as const) {
      exported[kind] = exported[kind].filter((item: ExportItem) => item.name.startsWith(prefix));
      expect(exported[kind]).toHaveLength(2);
      for (const item of exported[kind] as ExportItem[]) {
        expect(privacy.has(`${kind}:${item.name}`)).toBe(true);
        expect(item.is_private).toBe(privacy.get(`${kind}:${item.name}`));
        item.name += " Imported";
      }
    }
    for (const item of exported.series as ExportItem[]) for (const episode of item.episodes!) expect(episode).not.toHaveProperty("is_private");
    const source = resolve(process.env.E2E_RUN_DIR!, `scope-${randomUUID()}.json`);
    await writeFile(source, JSON.stringify(exported));
    // 导出往返使用管理员下载的本轮小型测试媒体作为输入，不让宿主 CLI 读取 API 私有目录。
    const mediaRoot = resolve(process.env.E2E_RUN_DIR!, `scope-media-${randomUUID()}`);
    const paths = new Set<string>();
    for (const kind of ["movies", "series"] as const) for (const item of exported[kind] as ExportItem[]) {
      for (const path of [item.poster_path, item.video_path, ...(item.episodes ?? []).map(episode => episode.video_path)]) if (path) paths.add(path);
    }
    for (const path of paths) {
      expect(path).toMatch(/^\/media\/(poster|video)\/[a-f0-9]{2}\/[a-f0-9]{32}\.(jpg|png|webp|mp4|webm|ogv)$/);
      const target = resolve(mediaRoot, path.slice("/media/".length));
      await mkdir(dirname(target), { recursive: true });
      const response = await api.request.get(path);
      expect(response.status()).toBe(200);
      await writeFile(target, await response.body());
    }
    const imported = await runImport(source, mediaRoot);
    expect(imported.code, imported.output).toBe(0);
    expect(imported.output).toContain("completed=4");
    const checkpoint = JSON.parse(await readFile(`${source}.movie-harbor-import-progress.json`, "utf8")) as Checkpoint;
    for (const kind of ["movies", "series"] as const) for (const item of exported[kind] as ExportItem[]) {
      const detail = await api.get<Movie | Series>(`/api/admin/${kind}/${checkpoint[kind][item.name].id}`);
      const originalName = item.name.slice(0, -" Imported".length);
      expect(privacy.has(`${kind}:${originalName}`)).toBe(true);
      expect(detail).toMatchObject({ name: item.name, is_private: privacy.get(`${kind}:${originalName}`), status: "draft" });
      if ("seasons" in detail) for (const season of detail.seasons) {
        expect(season).not.toHaveProperty("is_private");
        for (const episode of season.episodes) expect(episode).not.toHaveProperty("is_private");
      }
    }
  } finally { await api.dispose(); }
});
