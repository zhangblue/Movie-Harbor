import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { clearCsrfToken, setCsrfToken, type EpisodeResponse, type JsonValue, type SeriesResponse } from "@movie-harbor/api-client";
import { SeriesEditor } from "./SeriesEditor";
import { App } from "../app/App";
import { adminContentItem, adminContentPage, deferred, json, requestFormData, requestJson, series, session, type Request } from "../test/server";
import { installUploadXhr } from "../test/uploadXhr";

const stateUpdateGuard = vi.hoisted(() => ({ afterUnmount: false, violation: vi.fn() }));
vi.mock("react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react")>();
  return {
    ...actual,
    // 包装状态更新以检测卸载后的更新，在组件异步回归测试中使用。
    useState<T>(initial: T | (() => T)) {
      const [value, setValue] = actual.useState(initial);
      // 拦截组件卸载后的状态更新，在测试延迟事件时调用。
      const guardedSetValue: typeof setValue = (next) => {
        if (stateUpdateGuard.afterUnmount) {
          stateUpdateGuard.violation();
          return;
        }
        setValue(next);
      };
      return [value, guardedSetValue] as const;
    },
  };
});

const base = "/api/admin/series/series-1";
const episodePath = `${base}/seasons/s1/episodes/e1`;
// 构造可覆盖字段的单集数据，在剧集测试准备层级时调用。
function episode(overrides: Partial<EpisodeResponse> = {}): EpisodeResponse {
  return { id: "e1", season_id: "s1", number: 1, name: "来信", duration_seconds: 2700, status: "draft", version: 2, video: null, subtitle: null, published_at: null, archived_at: null, created_at: "2026-09-01", updated_at: "2026-09-01", ...overrides };
}
// 构造带季和单集的剧集详情，在编辑器测试准备数据时调用。
function detail(overrides: Partial<SeriesResponse> = {}) { return series({ status: "draft", seasons: [{ id: "s1", number: 1, episodes: [episode()] }], ...overrides }); }
// 构造可拦截写入的测试数据和模拟服务，在编辑器测试准备时调用。
function fixture(initial = detail(), intercept?: (r: Request) => Response | Promise<Response> | undefined) {
  let current = initial; let sequence = 1;
  const requests: Request[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const r: Request = { url, method: init.method ?? "GET", body: init.body instanceof FormData ? init.body : init.body ? JSON.parse(String(init.body)) as JsonValue : undefined, headers: new Headers(init.headers), credentials: init.credentials };
    requests.push(r); const custom = intercept?.(r); if (custom) return custom;
    if (url.endsWith("/session")) return json(session);
    if (url.endsWith("/genres")) return json([{ id: "g1", name: "剧情", enabled: true, sort_order: 1 }]);
    if (url.startsWith("/api/admin/contents") && r.method === "GET") return json(adminContentPage([
      adminContentItem({ id: current.id, kind: "series", name: current.name, status: current.status, version: current.version, created_at: current.created_at, poster_url: current.poster?.url ?? null }),
    ]));
    if (url === "/api/admin/movies") return json([]);
    if (url === "/api/admin/series" && r.method === "GET") return json([current]);
    if (url === "/api/admin/series" && r.method === "POST") { const body = requestJson<{ name: string; is_private: boolean }>(r); current = detail({ name: body.name, is_private: body.is_private, version: 1, seasons: [], poster: null }); return json(current, 201); }
    if (url === base && r.method === "GET") return json(current);
    if (url === `${base}/delete-impact`) return json({ name: current.name, version: current.version, season_count: current.seasons.length, episode_count: current.seasons.flatMap((s) => s.episodes).length, media_count: Number(!!current.poster) + current.seasons.flatMap((s) => s.episodes).filter((ep) => ep.video).length });
    if (url.endsWith("/delete-impact") && url.includes("/episodes/")) { const ep = current.seasons.flatMap((s) => s.episodes).find((value) => url.includes(`/${value.id}/`))!; return json({ display_name: ep.name, version: ep.version, season_count: 0, episode_count: 1, media_count: ep.video ? 1 : 0 }); }
    if (url.endsWith("/delete-impact") && url.includes("/seasons/")) { const season = current.seasons.find((value) => url.includes(`/${value.id}/`))!; return json({ display_name: `第 ${season.number} 季`, version: current.version, season_count: 1, episode_count: season.episodes.length, media_count: season.episodes.filter((ep) => ep.video).length }); }
    if (url.startsWith("/api/admin/media/")) {
      // 单集移除字幕会同时更新父级与单集版本，便于验证后续操作的并发校验。
      if (r.method === "DELETE" && url.includes("/subtitle?")) {
        const id = url.split("/")[5];
        const ep = current.seasons.flatMap((s) => s.episodes).find((e) => e.id === id)!;
        current = { ...current, version: current.version + 1 };
        ep.subtitle = null;
        ep.version++;
        return json({ version: ep.version, series_version: current.version });
      }
      const file = requestFormData(r).get("file") as File;
      const media = { id: "asset", url: "/media/new", local_path: "/media/new", original_name: file.name, mime_type: file.type, byte_size: file.size };
      current = { ...current, version: current.version + 1 };
      if (url.includes("/series/")) { current.poster = media; return json({ ...media, version: current.version }); }
      const id = url.split("/")[5]; const ep = current.seasons.flatMap((s) => s.episodes).find((e) => e.id === id)!;
      const slot = url.includes("/subtitle?") ? "subtitle" : "video";
      ep[slot] = media; ep.version++; return json({ ...media, version: ep.version, series_version: current.version });
    }
    if (url === base && r.method === "PATCH") {
      const body = requestJson<{ name: string; synopsis: string; year: number | null; genre_ids: string[]; version: number }>(r);
      current = { ...current, ...body, version: current.version + 1 };
      return json(current);
    }
    if (url === base && r.method === "DELETE") return json({ deleted_media_count: 1 });
    if (/\/series-1\/(publish|archive|draft)$/.test(url)) { current = { ...current, version: current.version + 1, status: url.endsWith("archive") ? "archived" : url.endsWith("draft") ? "draft" : "published" }; return json(current); }
    const seasonId = url.split("/")[6]; const season = current.seasons.find((s) => s.id === seasonId);
    if (url === `${base}/seasons`) { current = { ...current, version: current.version + 1, seasons: [...current.seasons, { id: `s${++sequence}`, number: requestJson<{ number: number }>(r).number, episodes: [] }] }; return json(current, 201); }
    if (season && !url.includes("/episodes")) {
      if (r.method === "DELETE") { current.seasons = current.seasons.filter((s) => s.id !== season.id); current = { ...current, version: current.version + 1 }; return json({ deleted_media_count: season.episodes.filter((ep) => ep.video).length }); }
      else {
        const update = requestJson<{ number: number; name?: string | null }>(r);
        season.number = update.number;
        if (update.name !== undefined) season.name = update.name;
      }
      current = { ...current, version: current.version + 1 }; return json(current);
    }
    if (season && url.endsWith("/episodes")) {
      const body = requestJson<{ name: string; number: number }>(r);
      season.episodes.push(episode({ id: `e${++sequence}`, season_id: season.id, version: 1, name: body.name, number: body.number, duration_seconds: null })); current = { ...current, version: current.version + 1 }; return json(current, 201);
    }
    const ep = season?.episodes.find((e) => e.id === url.split("/")[8]);
    if (ep && season) {
      if (r.method === "GET") return json({ episode: ep, series_version: current.version });
      if (r.method === "DELETE") { season.episodes = season.episodes.filter((e) => e.id !== ep.id); current.version++; return json({ deleted_media_count: ep.video ? 1 : 0 }); }
      const value = r.method === "PATCH"
        ? { ...ep, ...requestJson<{ number: number; name: string; duration_seconds: number | null; version: number }>(r), version: ep.version + 1 }
        : { ...ep, version: ep.version + 1, status: url.endsWith("archive") ? "archived" as const : url.endsWith("draft") ? "draft" as const : "published" as const };
      season.episodes = season.episodes.map((e) => e.id === ep.id ? value : e); current = { ...current, version: current.version + 1 };
      return json({ episode: value, series_version: current.version });
    }
    throw new Error(`Unexpected ${r.method} ${url}`);
  });
  return requests;
}
// 测试执行前准备隔离状态，避免用例互相影响。
beforeEach(() => {
  stateUpdateGuard.afterUnmount = false;
  stateUpdateGuard.violation.mockClear();
  setCsrfToken("session-csrf");
  let n = 0;
  vi.stubGlobal("URL", Object.assign(URL, { createObjectURL: vi.fn(() => `blob:${++n}`), revokeObjectURL: vi.fn() }));
  installUploadXhr();
});
// 测试执行后清理组件及模拟状态，避免影响后续用例。
afterEach(() => { cleanup(); clearCsrfToken(); vi.unstubAllGlobals(); });
// 渲染待测编辑器，在编辑器测试启动时调用。
function editor(id: string | null = "series-1") { return render(<SeriesEditor seriesId={id} onBack={() => {}} onExpired={() => {}} />); }
// 展开第一季，在需要操作单集的测试开始时调用。
async function expandFirst(user: ReturnType<typeof userEvent.setup>) { await user.click(await screen.findByRole("button", { name: "展开第 1 季" })); }

// 有已发布单集时仍可修改季名，清空后恢复序号显示。
it("renames a published season and restores its default display name", async () => {
  const requests = fixture(detail({ status: "published", seasons: [{ id: "s1", number: 1, episodes: [episode({ status: "published" })] }] }));
  const user = userEvent.setup();
  editor();
  await expandFirst(user);
  expect(screen.getByLabelText("季序号")).toBeDisabled();
  const name = screen.getByLabelText("季名称");
  await user.type(name, "彩蛋");
  await user.click(screen.getByRole("button", { name: "保存季名称" }));
  await screen.findByRole("heading", { name: "彩蛋" });
  expect(requests.find((request) => request.url.endsWith("/seasons/s1"))?.body).toMatchObject({ number: 1, name: "彩蛋" });
  await user.clear(screen.getByLabelText("季名称"));
  await user.click(screen.getByRole("button", { name: "保存季名称" }));
  await screen.findByRole("heading", { name: "第 1 季" });
  expect(requests.filter((request) => request.url.endsWith("/seasons/s1")).at(-1)?.body).toMatchObject({ name: null });
});

// 验证空白或超限字幕会阻止发布单集，重新选择有效文件后才先保存字幕再发布。
it.each([0, 5 * 1024 * 1024 + 1])("blocks episode publish for an invalid %s-byte subtitle selection", async (size) => {
  const video = { id: "video", url: "/media/video/ab/ab000000000000000000000000000002.webm", local_path: "/media/video", original_name: "episode.webm", mime_type: "video/webm", byte_size: 6 };
  const requests = fixture(detail({ seasons: [{ id: "s1", number: 1, episodes: [episode({ video })] }] }));
  const user = userEvent.setup();
  editor();
  await expandFirst(user);
  const file = screen.getByLabelText("字幕文件");
  await user.upload(file, new File([new Uint8Array(size)], "invalid.vtt", { type: "text/vtt" }));
  expect(screen.getByRole("alert")).toBeInTheDocument();
  const publish = screen.getByRole<HTMLButtonElement>("button", { name: "发布单集" });
  await act(async () => { fireEvent(publish.form!, new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: publish })); });
  expect(requests.filter((r) => r.method !== "GET")).toHaveLength(0);
  expect(publish).toBeDisabled();

  await user.upload(file, new File(["WEBVTT"], "episode.vtt", { type: "text/vtt" }));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  await user.click(publish);
  await screen.findByRole("button", { name: "归档单集" });
  expect(screen.getByText("已保存字幕：episode.vtt")).toBeInTheDocument();
  expect(requests.filter((r) => r.method !== "GET").map((r) => r.url)).toEqual([
    episodePath,
    "/api/admin/media/episodes/e1/subtitle?version=3&series_version=4",
    `${episodePath}/publish`,
  ]);
});

// 验证已发布剧集中的草稿单集使用最新父级和单集版本重试字幕，保留已保存视频。
it.each([
  ["episode.vtt", "text/vtt", "WEBVTT"],
  ["episode.ssa", "text/x-ssa", "[Script Info]"],
  ["episode.ass", "text/x-ass", "[Script Info]"],
])("retries %s without reuploading video for a draft episode in a published series", async (name, mimeType, contents) => {
  let rejected = true;
  const requests = fixture(detail({ status: "published" }), (r) => r.url.includes("/subtitle?") && rejected
    ? json({ error: "invalid subtitle", code: "media_content_mismatch" }, 422) : undefined);
  const user = userEvent.setup();
  editor();
  await expandFirst(user);
  await user.upload(screen.getByLabelText("视频文件"), new File(["video"], "episode.mp4", { type: "video/mp4" }));
  await user.upload(screen.getByLabelText("字幕文件"), new File([contents], name, { type: mimeType }));
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  expect(await screen.findByRole("link", { name: "已保存视频：episode.mp4" })).toBeInTheDocument();
  expect(await screen.findByText(/视频已保存，字幕可单独重试/)).toBeInTheDocument();
  expect(screen.getByText(`待上传：${name}（${contents.length} 字节）`)).toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent(/\.vtt.*\.ssa/);
  rejected = false;
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  await screen.findByText(`已保存字幕：${name}`);
  await user.click(screen.getByRole("button", { name: "移除字幕" }));
  await screen.findByText("尚未上传字幕");
  expect(requests.filter((r) => r.url.includes("/api/admin/media/")).map((r) => [r.method, r.url])).toEqual([
    ["POST", "/api/admin/media/episodes/e1/video?version=3"],
    ["POST", "/api/admin/media/episodes/e1/subtitle?version=4&series_version=5"],
    ["POST", "/api/admin/media/episodes/e1/subtitle?version=5&series_version=6"],
    ["DELETE", "/api/admin/media/episodes/e1/subtitle?version=6&series_version=7"],
  ]);
});

// 验证已发布单集显示视频和字幕下载，无字幕写入控件。
it("offers admin downloads for a published episode without subtitle write controls", async () => {
  const videoUrl = "/media/video/ab/ab000000000000000000000000000002.webm";
  const subtitleUrl = "/media/subtitle/0c/0c000000000000000000000000000002.vtt";
  fixture(detail({ status: "published", seasons: [{ id: "s1", number: 1, episodes: [episode({
    status: "published",
    video: { id: "video", url: videoUrl, local_path: videoUrl, original_name: "单集.webm", mime_type: "video/webm", byte_size: 6 },
    subtitle: { id: "subtitle", url: subtitleUrl, local_path: subtitleUrl, original_name: "单集字幕.vtt", mime_type: "text/vtt", byte_size: 8 },
  })] }] }));
  const user = userEvent.setup();
  editor();
  await expandFirst(user);
  expect(screen.getByRole("link", { name: "下载视频" })).toHaveAttribute("href", "/media/download/video/ab/ab000000000000000000000000000002.webm");
  expect(screen.getByRole("link", { name: "下载字幕" })).toHaveAttribute("href", "/media/download/subtitle/0c/0c000000000000000000000000000002.vtt");
  expect(screen.queryByLabelText("字幕文件")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "移除字幕" })).not.toBeInTheDocument();
});

// 防止忽略初始访问范围或为子项增加独立的隐私控制。
// 验证创建整剧时保存访问范围且季不单独保存范围。
it.each([false, true])("creates a whole series with selected privacy %s and keeps privacy out of its seasons", async (isPrivate) => {
  const requests = fixture();
  const user = userEvent.setup();
  editor(null);
  const selector = await screen.findByRole("group", { name: "访问范围" });
  expect(within(selector).getByRole("radio", { name: /^公开/ })).toBeChecked();
  expect(screen.getByText("整个剧集及所有季、单集仅登录后可见")).toBeInTheDocument();
  if (isPrivate) await user.click(within(selector).getByRole("radio", { name: /^私密/ }));
  await user.type(screen.getByLabelText("剧集名称"), "新建剧集");
  await user.click(screen.getByRole("button", { name: "创建草稿" }));
  await screen.findByRole("button", { name: "保存剧集草稿" });
  expect(requests.find((request) => request.url === "/api/admin/series" && request.method === "POST")!.body)
    .toEqual({ name: "新建剧集", is_private: isPrivate });
  expect(screen.getAllByRole("group", { name: "访问范围" })).toHaveLength(1);
  expect(screen.getByRole("radio", { name: isPrivate ? /^私密/ : /^公开/ })).toBeChecked();
  expect(screen.getByRole("radio", { name: /^私密/ })).toBeDisabled();
  const structure = screen.getByRole("region", { name: "季与单集" });
  expect(within(structure).queryByRole("radio")).not.toBeInTheDocument();
  expect(within(structure).queryByRole("group", { name: "访问范围" })).not.toBeInTheDocument();
  expect(requests.find((request) => request.url.endsWith("/seasons"))!.body).not.toHaveProperty("is_private");
});

// 验证各状态剧集仅在基本信息显示访问范围。
it.each(["draft", "published", "archived"] as const)("shows existing %s series scope only in basic information and never in child editors", async (status) => {
  const requests = fixture(detail({ status, is_private: true }));
  const user = userEvent.setup();
  editor();
  await expandFirst(user);
  expect(screen.getAllByRole("group", { name: "访问范围" })).toHaveLength(1);
  const basic = screen.getByRole("region", { name: "基本信息" });
  expect(within(basic).getByRole("radio", { name: /^私密/ })).toBeChecked();
  within(basic).getAllByRole("radio").forEach((radio) => expect(radio).toBeDisabled());
  const structure = screen.getByRole("region", { name: "季与单集" });
  expect(within(structure).queryByRole("radio")).not.toBeInTheDocument();
  expect(within(structure).queryByText("访问范围")).not.toBeInTheDocument();
  if (status === "draft") {
    await user.click(screen.getByRole("button", { name: "保存剧集草稿" }));
    expect(requests.find((request) => request.method === "PATCH")!.body).not.toHaveProperty("is_private");
  }
  expect(requests.some((request) => request.url.endsWith("/privacy"))).toBe(false);
});

// 验证显示已保存单集的视频路径，无视频时不显示路径。
it("shows each persisted episode video path and no path for an episode without a video", async () => {
  fixture(detail({ seasons: [{ id: "s1", number: 1, episodes: [
    episode({ id: "e1", video: {
      id: "video-1", url: "/media/video/ab/ab000000000000000000000000000001.mp4",
      local_path: "/media/video/ab/ab000000000000000000000000000001.mp4",
      original_name: "first.mp4", mime_type: "video/mp4", byte_size: 1,
    } }),
    episode({ id: "e2", name: "无视频", video: null }),
    episode({ id: "e3", name: "第二集", video: {
      id: "video-2", url: "/media/video/cd/cd000000000000000000000000000002.mp4",
      local_path: "/media/video/cd/cd000000000000000000000000000002.mp4",
      original_name: "second.mp4", mime_type: "video/mp4", byte_size: 2,
    } }),
  ] }] }));
  const user = userEvent.setup();
  editor();
  await expandFirst(user);
  expect(screen.getByText("/media/video/ab/ab000000000000000000000000000001.mp4")).toBeInTheDocument();
  expect(screen.getByText("/media/video/cd/cd000000000000000000000000000002.mp4")).toBeInTheDocument();
  const noVideoEpisode = screen.getByRole("form", { name: "第 1 集 · 无视频" });
  expect(within(noVideoEpisode).getByText("尚未上传视频")).toBeInTheDocument();
  expect(within(noVideoEpisode).queryByText("本地存储路径：")).not.toBeInTheDocument();
});

// 验证首集视频进度与处理状态不影响其他单集草稿。
it("isolates first-episode video progress through processing and preserves its sibling draft", async () => {
  const uploads = installUploadXhr({ manual: true });
  fixture(detail({ seasons: [{ id: "s1", number: 1, episodes: [
    episode({ id: "e1", number: 1, name: "来信" }),
    episode({ id: "e2", number: 2, name: "回声" }),
  ] }] }));
  const user = userEvent.setup();
  editor();
  await expandFirst(user);

  const firstEpisode = screen.getByRole("form", { name: /第 1 集/ });
  const secondEpisode = screen.getByRole("form", { name: /第 2 集/ });
  await user.clear(within(secondEpisode).getByLabelText("单集名称"));
  await user.type(within(secondEpisode).getByLabelText("单集名称"), "未保存回声");
  await user.upload(within(firstEpisode).getByLabelText("视频文件"), new File(["video"], "first.mp4", { type: "video/mp4" }));
  await user.click(within(firstEpisode).getByRole("button", { name: "保存单集草稿" }));

  let current!: ReturnType<typeof uploads.next>;
  await waitFor(() => { current = uploads.next(); });
  act(() => current.progress(42, 100));
  expect(within(firstEpisode).getByText("42%")).toBeInTheDocument();
  expect(within(firstEpisode).getByRole("progressbar", { name: "视频上传进度" })).toBeInTheDocument();
  expect(within(secondEpisode).queryByRole("progressbar", { name: "视频上传进度" })).not.toBeInTheDocument();

  act(() => current.finishUpload());
  expect(within(firstEpisode).getByText("上传完成，正在校验并保存…")).toBeInTheDocument();
  await act(async () => { await current.respondFromFetch(); });

  expect(await within(firstEpisode).findByRole("link", { name: "已保存视频：first.mp4" })).toBeInTheDocument();
  expect(within(firstEpisode).queryByRole("progressbar", { name: "视频上传进度" })).not.toBeInTheDocument();
  expect(within(secondEpisode).getByLabelText("单集名称")).toHaveValue("未保存回声");
});

// 验证容量不可用时保留单集原视频和待传文件，并跳过发布。
it("clears a failed episode upload progress, retains its file, and skips publication", async () => {
  const oldVideo = { id: "old", url: "/media/old", local_path: "/media/old", original_name: "old.mp4", mime_type: "video/mp4", byte_size: 3 };
  const uploads = installUploadXhr({ manual: true });
  const initial = detail({ seasons: [{ id: "s1", number: 1, episodes: [episode({ video: oldVideo })] }] });
  const requests = fixture(initial, (request) => request.url.includes("/media/episodes/")
    ? json({ error: "upload failed", code: "storage_capacity_unavailable" }, 503)
    : undefined);
  const user = userEvent.setup();
  editor();
  await expandFirst(user);

  const firstEpisode = screen.getByRole("form", { name: /第 1 集/ });
  await user.upload(within(firstEpisode).getByLabelText("视频文件"), new File(["bad"], "broken.mp4", { type: "video/mp4" }));
  await user.click(within(firstEpisode).getByRole("button", { name: "发布单集" }));

  let current!: ReturnType<typeof uploads.next>;
  await waitFor(() => { current = uploads.next(); });
  act(() => current.progress(42, 100));
  expect(within(firstEpisode).getByRole("progressbar", { name: "视频上传进度" })).toBeInTheDocument();
  act(() => current.finishUpload());
  await act(async () => { await current.respondFromFetch(); });

  expect(await screen.findByRole("alert")).toHaveTextContent("暂时无法读取媒体卷容量，请稍后重试。");
  expect(within(firstEpisode).queryByRole("progressbar", { name: "视频上传进度" })).not.toBeInTheDocument();
  expect(within(firstEpisode).getByText(/待上传：broken.mp4/)).toBeInTheDocument();
  expect(requests.some((request) => request.url === `${episodePath}/publish`)).toBe(false);
  expect(within(firstEpisode).getByRole("link", { name: "已保存视频：old.mp4" })).toHaveAttribute("href", "/media/old");
});

// 验证卸载后上传事件不再更新单集行状态。
it("does not update episode-row state when upload events settle after unmount", async () => {
  const uploads = installUploadXhr({ manual: true });
  fixture(detail());
  const user = userEvent.setup();
  const view = editor();
  await expandFirst(user);

  const firstEpisode = screen.getByRole("form", { name: /第 1 集/ });
  await user.upload(within(firstEpisode).getByLabelText("视频文件"), new File(["video"], "first.mp4", { type: "video/mp4" }));
  await user.click(within(firstEpisode).getByRole("button", { name: "保存单集草稿" }));
  let current!: ReturnType<typeof uploads.next>;
  await waitFor(() => { current = uploads.next(); });
  view.unmount();
  stateUpdateGuard.afterUnmount = true;

  await act(async () => {
    current.progress(42, 100);
    current.networkError();
    await Promise.resolve();
  });
  expect(stateUpdateGuard.violation).not.toHaveBeenCalled();
});

// 验证剧集海报通过普通请求上传而不创建上传请求对象。
it("keeps series poster uploads on fetch without creating an upload XMLHttpRequest", async () => {
  const uploads = installUploadXhr({ manual: true });
  const requests = fixture(detail());
  const user = userEvent.setup();
  editor();
  await screen.findByLabelText("剧集名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["poster"], "series.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "保存剧集草稿" }));

  await waitFor(() => {
    const posterFetches = requests.filter((request) => request.url.includes("/media/series/")).length;
    expect(posterFetches + uploads.pendingCount()).toBe(1);
  });
  expect(uploads.pendingCount()).toBe(0);
  expect(requests.filter((request) => request.url.includes("/media/series/") && request.method === "POST")).toHaveLength(1);
});

// 验证既有季默认独立折叠且不丢失输入。
it("defaults existing seasons to independent accessible collapses without losing input", async () => {
  fixture(detail({ seasons: [
    { id: "s1", number: 1, episodes: [episode()] },
    { id: "s2", number: 2, episodes: [episode({ id: "e2", season_id: "s2", name: "回声" })] },
  ] }));
  const user = userEvent.setup();
  editor();

  const first = await screen.findByRole("button", { name: "展开第 1 季" });
  const second = screen.getByRole("button", { name: "展开第 2 季" });
  const firstCard = screen.getByRole("article", { name: "第 1 季" });
  const firstBodyId = first.getAttribute("aria-controls");
  const firstBody = firstBodyId ? document.getElementById(firstBodyId) : null;
  expect(first).toHaveAttribute("aria-expanded", "false");
  expect(firstBodyId).not.toBeNull();
  expect(firstCard).toContainElement(firstBody);
  expect(firstBody).toHaveAttribute("hidden");
  expect(second).toHaveAttribute("aria-expanded", "false");
  expect(screen.getAllByText("1 集")).toHaveLength(2);
  expect(within(firstCard).getByLabelText("季序号")).not.toBeVisible();

  await user.click(first);
  expect(screen.getByRole("button", { name: "折叠第 1 季" })).toHaveAttribute("aria-expanded", "true");
  expect(firstBody).not.toHaveAttribute("hidden");
  const name = within(firstCard).getByLabelText("单集名称");
  await user.type(name, "未保存");
  await user.click(second);
  expect(screen.getByRole("button", { name: "折叠第 2 季" })).toHaveAttribute("aria-expanded", "true");

  await user.click(screen.getByRole("button", { name: "折叠第 1 季" }));
  expect(screen.getByRole("button", { name: "折叠第 2 季" })).toHaveAttribute("aria-expanded", "true");
  await user.click(screen.getByRole("button", { name: "展开第 1 季" }));
  expect(within(firstCard).getByLabelText("单集名称")).toHaveValue("来信未保存");

  await user.click(within(firstCard).getByRole("button", { name: "添加一集" }));
  const draft = within(firstCard).getByRole("form", { name: "新单集草稿" });
  const draftName = within(draft).getByLabelText("单集名称");
  await user.type(draftName, "新草稿");
  await user.click(screen.getByRole("button", { name: "折叠第 1 季" }));
  await user.click(screen.getByRole("button", { name: "展开第 1 季" }));
  expect(within(screen.getByRole("form", { name: "新单集草稿" })).getByLabelText("单集名称")).toHaveValue("新草稿");
});

// 验证草稿转查看模式时折叠既有季且后续刷新不重置。
it("collapses existing seasons when a draft enters view mode without resetting later view refreshes", async () => {
  fixture();
  const user = userEvent.setup();
  editor();
  await user.click(await screen.findByRole("button", { name: "展开第 1 季" }));
  expect(screen.getByRole("button", { name: "折叠第 1 季" })).toHaveAttribute("aria-expanded", "true");

  await user.click(screen.getByRole("button", { name: "发布剧集" }));
  await screen.findByRole("heading", { name: "查看剧集" });
  expect(await screen.findByRole("button", { name: "展开第 1 季" })).toHaveAttribute("aria-expanded", "false");

  await user.click(screen.getByRole("button", { name: "展开第 1 季" }));
  await user.click(screen.getByRole("button", { name: "归档剧集" }));
  expect(await screen.findByRole("button", { name: "折叠第 1 季" })).toHaveAttribute("aria-expanded", "true");
});

// 验证只展开新增季并在层级更新时保留已展开季。
it("opens only a newly added season and keeps opened seasons across hierarchy updates", async () => {
  fixture();
  const user = userEvent.setup();
  editor();

  await user.click(await screen.findByRole("button", { name: "展开第 1 季" }));
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  await screen.findByText("单集草稿已保存。");
  expect(screen.getByRole("button", { name: "折叠第 1 季" })).toHaveAttribute("aria-expanded", "true");

  await user.click(screen.getByRole("button", { name: "添加一季" }));
  expect(await screen.findByRole("button", { name: "折叠第 2 季" })).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByRole("button", { name: "折叠第 1 季" })).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByText("0 集")).toBeInTheDocument();
  expect(screen.getByRole("form", { name: "新单集草稿" })).toBeVisible();
});

// 验证季的保存和删除按钮等高且底部对齐。
it("renders the season save and delete actions at the same explicit height and bottom alignment", async () => {
  fixture();
  const user = userEvent.setup();
  editor();
  await user.click(await screen.findByRole("button", { name: "展开第 1 季" }));

  const save = screen.getByRole("button", { name: "保存季序号" });
  const remove = screen.getByRole("button", { name: "删除本季" });
  const numberForm = save.closest("form");
  const controls = numberForm?.parentElement;

  expect(numberForm).not.toBeNull();
  expect(controls).not.toBeNull();
  expect(getComputedStyle(save).height).toBe("38px");
  expect(getComputedStyle(remove).height).toBe("38px");
  expect(getComputedStyle(numberForm as HTMLElement).alignItems).toBe("flex-end");
  expect(getComputedStyle(controls as HTMLElement).alignItems).toBe("flex-end");
});

// 验证子项同步删除后停留剧集页并刷新。
it("stays on the series page, reports synchronous child deletion, and refreshes", async () => {
  const requests = fixture();
  const user = userEvent.setup();
  render(<SeriesEditor seriesId="series-1" onBack={() => {}} onExpired={() => {}} />);
  await expandFirst(user);
  await user.click(await screen.findByRole("button", { name: "删除单集" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除单集" }));
  await user.type(dialog.getByLabelText("输入完整内容名称"), "来信");
  await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  expect(await screen.findByRole("status")).toHaveTextContent("内容及其媒体文件已删除");
  expect(screen.getByRole("heading", { name: "编辑剧集草稿" })).toBeInTheDocument();
  const deletionIndex = requests.findIndex((r) => r.url === episodePath && r.method === "DELETE");
  expect(requests.slice(deletionIndex + 1).some((r) => r.url === base && r.method === "GET")).toBe(true);
});

// 验证子项删除使用服务端最新影响及返回版本。
it("requires the authoritative child impact and deletes with its returned version", async () => {
  const requests = fixture(detail(), (r) => r.url === `${episodePath}/delete-impact`
    ? json({ display_name: "服务器最新单集名", version: 9, season_count: 0, episode_count: 1, media_count: 1 }) : undefined);
  const user = userEvent.setup(); editor();
  await expandFirst(user);
  await user.click(await screen.findByRole("button", { name: "删除单集" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除单集" }));
  expect(dialog.getByText("媒体文件：1")).toBeInTheDocument();
  expect(dialog.queryByText(/独占媒体|共享媒体|自动重试/)).not.toBeInTheDocument();
  await user.type(dialog.getByLabelText("输入完整内容名称"), "服务器最新单集名");
  await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  await waitFor(() => expect(requests.find((r) => r.url === episodePath && r.method === "DELETE")?.body).toEqual({ version: 9 }));
});

// 验证媒体删除失败时保留子项删除弹窗和表单。
it("keeps a child deletion dialog and its form when media deletion fails", async () => {
  const requests = fixture(detail(), (r) => r.url === episodePath && r.method === "DELETE"
    ? json({ error: "media deletion failed", code: "media_delete_failed" }, 500)
    : undefined);
  const user = userEvent.setup(); editor();
  await expandFirst(user);
  await user.click(await screen.findByRole("button", { name: "删除单集" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除单集" }));
  await user.type(dialog.getByLabelText("输入完整内容名称"), "来信");
  await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("删除失败，内容和媒体文件已保留，请检查媒体目录权限后重试。");
  expect(dialog.getByLabelText("输入完整内容名称")).toHaveValue("来信");
  expect(requests.filter((r) => r.url === episodePath && r.method === "DELETE")).toHaveLength(1);
});

// 验证子项删除已提交但收尾失败时刷新并警告而非重试。
it("refreshes a committed child deletion and warns instead of offering a retry", async () => {
  let committed = false;
  const requests = fixture(detail(), (r) => {
    if (r.url === episodePath && r.method === "DELETE") {
      committed = true;
      return json({ error: "media deletion finalization failed", code: "media_delete_finalization_failed" }, 500);
    }
    if (committed && r.url === base && r.method === "GET") return json(detail({ version: 4, seasons: [] }));
  });
  const user = userEvent.setup(); editor();
  await expandFirst(user);
  await user.click(await screen.findByRole("button", { name: "删除单集" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除单集" }));
  await user.type(dialog.getByLabelText("输入完整内容名称"), "来信");
  await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("内容已删除，但媒体文件清理未完成。请检查媒体目录权限并重启服务，系统将在启动时继续恢复。");
  expect(screen.queryByRole("dialog", { name: "永久删除单集" })).not.toBeInTheDocument();
  expect(screen.queryByText("来信")).not.toBeInTheDocument();
  const deletionIndex = requests.findIndex((r) => r.url === episodePath && r.method === "DELETE");
  expect(requests.slice(deletionIndex + 1).some((r) => r.url === base && r.method === "GET")).toBe(true);
});

// 验证剧集海报替换已提交但收尾失败时刷新并警告。
it("reloads a committed series-poster replacement and shows the finalization warning", async () => {
  let committed = false;
  const authoritative = detail({ version: 5, poster: { id: "new-poster", url: "/media/new-poster", local_path: "/media/new-poster", original_name: "new.png", mime_type: "image/png", byte_size: 3 } });
  fixture(detail(), (r) => {
    if (r.url.includes("/media/series/") && r.method === "POST") {
      committed = true;
      return json({ error: "media replacement finalization failed", code: "media_replace_finalization_failed" }, 500);
    }
    if (committed && r.url === base && r.method === "GET") return json(authoritative);
  });
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["new"], "new.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "保存剧集草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("媒体已更新，但媒体存储收尾未完成。系统将在服务下次启动时继续恢复，请稍后刷新确认。");
  expect(screen.getByRole("link", { name: /已保存海报/ })).toHaveAttribute("href", "/media/new-poster");
  expect(screen.queryByText(/待上传：new.png/)).not.toBeInTheDocument();
});

// 验证单集视频替换已提交后刷新并清除待上传文件。
it("reloads a committed episode-video replacement and clears its pending file", async () => {
  let committed = false;
  const savedVideo = { id: "new-video", url: "/media/new-video", local_path: "/media/new-video", original_name: "new.mp4", mime_type: "video/mp4", byte_size: 3 };
  const authoritative = detail({ version: 5, seasons: [{ id: "s1", number: 1, episodes: [episode({ version: 4, video: savedVideo })] }] });
  fixture(detail(), (r) => {
    if (r.url.includes("/api/admin/media/episodes/") && r.method === "POST") {
      committed = true;
      return json({ error: "media replacement finalization failed", code: "media_replace_finalization_failed" }, 500);
    }
    if (committed && r.url === base && r.method === "GET") return json(authoritative);
  });
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await expandFirst(user);
  await user.upload(screen.getByLabelText("视频文件"), new File(["new"], "new.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("媒体已更新，但媒体存储收尾未完成。系统将在服务下次启动时继续恢复，请稍后刷新确认。");
  expect(screen.getByRole("link", { name: /已保存视频/ })).toHaveAttribute("href", "/media/new-video");
  expect(screen.queryByText(/待上传：new.mp4/)).not.toBeInTheDocument();
});

// 验证剧集海报收尾失败只清除海报并保留待上传单集视频。
it("a series-poster finalization clears only that target and retains a pending episode video", async () => {
  let committed = false;
  const authoritative = detail({ version: 5, poster: { id: "new-poster", url: "/media/new-poster", local_path: "/media/new-poster", original_name: "new.png", mime_type: "image/png", byte_size: 3 } });
  const requests = fixture(detail(), (r) => {
    if (r.url.includes("/api/admin/media/series/") && r.method === "POST") {
      committed = true;
      return json({ error: "media replacement finalization failed", code: "media_replace_finalization_failed" }, 500);
    }
    if (committed && r.url === base && r.method === "GET") return json(authoritative);
  });
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["poster"], "new.png", { type: "image/png" }));
  await user.upload(screen.getByLabelText("视频文件"), new File(["video"], "later.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存剧集草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("媒体已更新，但媒体存储收尾未完成。系统将在服务下次启动时继续恢复，请稍后刷新确认。");
  expect(screen.queryByText(/待上传：new.png/)).not.toBeInTheDocument();
  expect(screen.getByText(/待上传：later.mp4/)).toBeInTheDocument();
  expect(requests.filter((r) => r.url.includes("/api/admin/media/")).map((r) => r.url)).toEqual(["/api/admin/media/series/series-1/poster?version=4"]);
});

// 验证单集视频收尾失败只清除视频并保留待上传海报。
it("an episode finalization clears only its video and retains a pending series poster", async () => {
  let committed = false;
  const savedVideo = { id: "new-video", url: "/media/new-video", local_path: "/media/new-video", original_name: "new.mp4", mime_type: "video/mp4", byte_size: 3 };
  const authoritative = detail({ version: 5, seasons: [{ id: "s1", number: 1, episodes: [episode({ version: 4, video: savedVideo })] }] });
  fixture(detail(), (r) => {
    if (r.url.includes("/api/admin/media/episodes/") && r.method === "POST") {
      committed = true;
      return json({ error: "media replacement finalization failed", code: "media_replace_finalization_failed" }, 500);
    }
    if (committed && r.url === base && r.method === "GET") return json(authoritative);
  });
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await expandFirst(user);
  await user.upload(screen.getByLabelText("海报文件"), new File(["poster"], "later.png", { type: "image/png" }));
  await user.upload(screen.getByLabelText("视频文件"), new File(["video"], "new.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("媒体已更新，但媒体存储收尾未完成。系统将在服务下次启动时继续恢复，请稍后刷新确认。");
  expect(screen.queryByText(/待上传：new.mp4/)).not.toBeInTheDocument();
  expect(screen.getByText(/待上传：later.png/)).toBeInTheDocument();
});

// 验证整剧删除已提交但收尾失败时返回并保留警告。
it("returns from a committed whole-series deletion and leaves a persistent warning", async () => {
  let committed = false;
  fixture(detail(), (r) => {
    if (r.url === base && r.method === "DELETE") {
      committed = true;
      return json({ error: "media deletion finalization failed", code: "media_delete_finalization_failed" }, 500);
    }
    if (committed && r.url.startsWith("/api/admin/contents") && r.method === "GET") return json(adminContentPage([]));
  });
  const user = userEvent.setup(); render(<App />);
  await user.click(within(await screen.findByRole("row", { name: /长夜航线/ })).getByRole("button", { name: "编辑" }));
  await user.click(await screen.findByRole("button", { name: "永久删除剧集" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除剧集" }));
  await user.type(dialog.getByLabelText("输入完整内容名称"), "长夜航线");
  await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  expect(await screen.findByRole("heading", { name: "内容管理" })).toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent("内容已删除，但媒体文件清理未完成。请检查媒体目录权限并重启服务，系统将在启动时继续恢复。");
  expect(screen.queryByRole("dialog", { name: "永久删除剧集" })).not.toBeInTheDocument();
});

// 验证替换失败时使用固定提示并保留原海报。
it("uses the fixed replacement failure message and keeps the original series poster", async () => {
  fixture(detail(), (r) => r.url.includes("/media/series/")
    ? json({ error: "replacement failed", code: "media_replace_failed" }, 500)
    : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["poster"], "new.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "保存剧集草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("替换失败，原媒体文件已保留，请检查媒体目录权限后重试。");
  expect(screen.getByRole("link", { name: /已保存海报/ })).toBeInTheDocument();
});

// 验证媒体内容不匹配时显示本地化提示。
it("shows a localized upload message for a media content mismatch", async () => {
  fixture(detail(), (r) => r.url.includes("/media/series/")
    ? json({ error: "media content does not match its declared type", code: "media_content_mismatch" }, 415)
    : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["not an image"], "broken.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "保存剧集草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("上传失败：文件内容与声明的类型不匹配，请确认文件格式正确且未损坏。");
});

// 验证无法加载最新删除影响时不打开子项确认框。
it("does not open child deletion confirmation when authoritative impact cannot load", async () => {
  const requests = fixture(detail(), (r) => r.url === `${episodePath}/delete-impact`
    ? json({ error: "offline" }, 503) : undefined);
  const user = userEvent.setup(); editor();
  await expandFirst(user);
  await user.click(await screen.findByRole("button", { name: "删除单集" }));
  await screen.findByRole("alert");
  expect(screen.queryByRole("dialog", { name: "永久删除单集" })).not.toBeInTheDocument();
  expect(requests.some((r) => r.url === episodePath && r.method === "DELETE")).toBe(false);
});

// 验证基本信息、空季名称的默认标题和可释放的海报预览。
it("loads basic information and default season titles with a disposable poster preview", async () => {
  fixture(); const user = userEvent.setup(); const view = editor();
  expect(await screen.findByLabelText("剧集名称")).toHaveValue("长夜航线");
  expect(screen.getByLabelText("首播年份")).toHaveValue(2026);
  expect(screen.getByRole("heading", { name: "基本信息" })).toBeInTheDocument();
  expect(screen.getByRole("heading", { name: "季与单集" })).toBeInTheDocument();
  expect(screen.getByLabelText("季序号")).toHaveValue(1);
  expect(screen.getByLabelText("季名称")).toHaveValue("");
  expect(screen.getByLabelText("季名称")).toHaveAttribute("placeholder", "第 1 季");
  const input = screen.getByLabelText("海报文件");
  await user.upload(input, new File(["a"], "a.png", { type: "image/png" }));
  fireEvent.change(input, { target: { files: [] } });
  expect(screen.getByRole("img")).toHaveAttribute("src", "blob:1");
  await user.upload(input, new File(["b"], "b.png", { type: "image/png" }));
  expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:1");
  view.unmount(); expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:2");
});

// 验证创建具名剧集及首季并要求管理员输入首集名称。
it("creates a named series and one season, requiring the administrator to name its initial episode", async () => {
  const requests = fixture(); const user = userEvent.setup(); editor(null);
  await user.type(await screen.findByLabelText("剧集名称"), "新剧"); await user.click(screen.getByRole("button", { name: "创建草稿" }));
  expect(requests.find((r) => r.url === "/api/admin/series" && r.method === "POST")?.body)
    .toEqual({ name: "新剧", is_private: false });
  const name = await screen.findByLabelText("单集名称"); expect(name).toHaveValue("");
  expect(within(screen.getByRole("form", { name: "新单集草稿" })).getByText("保存单集草稿后可填写时长并上传视频。")).toBeInTheDocument();
  expect(screen.getAllByLabelText("季序号")).toHaveLength(1); expect(screen.getAllByLabelText("集序号")).toHaveLength(1);
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  expect(requests.filter((r) => r.url.endsWith("/episodes"))).toHaveLength(0);
  await user.type(name, "第一封信"); await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  await screen.findByText("单集草稿已保存。");
  expect(requests.find((r) => r.url.endsWith("/episodes"))?.body).toEqual({ version: 2, number: 1, name: "第一封信" });
});

// 防止 App 仍使用创建前的空身份而丢失首集输入行。
// 验证离开后返回时保留已创建剧集身份与首集。
it("keeps the created series identity and initial episode when navigating away and back", async () => {
  const requests = fixture(); const user = userEvent.setup(); render(<App />);
  await user.click(await screen.findByRole("button", { name: /新建内容/ }));
  await user.selectOptions(screen.getByLabelText("新建内容形态"), "series");
  await user.type(await screen.findByLabelText("剧集名称"), "可恢复新剧");
  await user.click(screen.getByRole("button", { name: "创建草稿" }));
  expect(await screen.findByLabelText("单集名称")).toHaveValue("");
  await user.click(screen.getByRole("button", { name: "系统设置" }));
  await user.click(screen.getByRole("button", { name: "内容管理" }));
  expect(await screen.findByLabelText("剧集名称")).toHaveValue("可恢复新剧");
  expect(screen.getByLabelText("单集名称")).toHaveValue("");
  expect(requests.filter((r) => r.url === "/api/admin/series" && r.method === "POST")).toHaveLength(1);
});

// 防止剧集创建成功但默认季创建失败时留下无法访问的孤立内容。
// 验证保留部分初始化的剧集以便明确重试创建首季。
it("preserves a partially initialized series so its first season can be retried explicitly", async () => {
  let failInitialSeason = true;
  const requests = fixture(undefined, (r) => r.url.endsWith("/seasons") && r.method === "POST" && failInitialSeason ? json({ error: "offline" }, 503) : undefined);
  const user = userEvent.setup(); render(<App />);
  await user.click(await screen.findByRole("button", { name: /新建内容/ }));
  await user.selectOptions(screen.getByLabelText("新建内容形态"), "series");
  await user.type(await screen.findByLabelText("剧集名称"), "未完成新剧");
  await user.click(screen.getByRole("button", { name: "创建草稿" }));
  await screen.findByRole("alert");
  await user.click(screen.getByRole("button", { name: "系统设置" }));
  await user.click(screen.getByRole("button", { name: "内容管理" }));
  expect(await screen.findByLabelText("剧集名称")).toHaveValue("未完成新剧");
  failInitialSeason = false;
  await user.click(screen.getByRole("button", { name: "添加一季" }));
  expect(await screen.findByLabelText("单集名称")).toHaveValue("");
  expect(requests.filter((r) => r.url === "/api/admin/series" && r.method === "POST")).toHaveLength(1);
});

// 防止使用保存或上传前的父级版本发布，以及海报预览地址泄漏。
// 验证发布时串联剧集和海报保存返回的版本。
it("chains the saved series and poster versions into publication", async () => {
  const requests = fixture(); const user = userEvent.setup(); editor();
  await screen.findByLabelText("剧集名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["poster"], "series.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "发布剧集" }));
  await waitFor(() => expect(screen.getByLabelText("剧集名称")).toBeDisabled());
  const writes = requests.filter((r) => r.method !== "GET");
  expect(writes.map((r) => r.url)).toEqual([base, "/api/admin/media/series/series-1/poster?version=4", `${base}/publish`]);
  expect(writes[2].body).toEqual({ version: 5 });
  expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:1");
});

// 验证提示剧集需要已发布可播放单集但不强制海报。
it("explains that a series needs a published playable episode without requiring a poster", async () => {
  fixture(detail({ poster: null }), (r) => r.url.endsWith("/publish")
    ? json({ error: "validation", fields: ["poster", "episodes"] }, 422)
    : undefined);
  const user = userEvent.setup();
  editor();
  await screen.findByLabelText("剧集名称");
  await user.click(screen.getByRole("button", { name: "发布剧集" }));
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent("发布剧集失败：当前剧集没有已发布的单集。请先为单集上传可播放视频并发布至少一集，然后再发布整个剧集。");
  expect(alert).not.toHaveTextContent("海报");
});

// 确保更新和上传只影响单集，并将两个版本传递给后续写入。
// 验证独立保存单集和视频并保留其他单集未保存输入。
it("saves one episode and its video independently, retaining another episode's unsaved input", async () => {
  const requests = fixture(detail({ seasons: [{ id: "s1", number: 1, episodes: [episode(), episode({ id: "e2", number: 2, name: "回信" })] }] }));
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await expandFirst(user);
  await user.type(screen.getAllByLabelText("单集名称")[1], "未保存");
  await user.upload(screen.getAllByLabelText("视频文件")[0], new File(["v"], "one.mp4", { type: "video/mp4" }));
  await user.click(screen.getAllByRole("button", { name: "保存单集草稿" })[0]);
  await screen.findByText("单集草稿已保存。");
  expect(screen.getAllByLabelText("单集名称")[1]).toHaveValue("回信未保存");
  await user.click(screen.getByRole("button", { name: "添加一季" })); await screen.findByRole("heading", { name: "第 2 季" });
  const writes = requests.filter((r) => r.method !== "GET");
  expect(writes.map((r) => r.url)).toEqual([episodePath, "/api/admin/media/episodes/e1/video?version=3", `${base}/seasons`]);
  expect(writes[0].body).toEqual({ version: 2, number: 1, name: "来信", duration_seconds: 2700 });
  expect(writes[2].body).toEqual({ version: 5, number: 2 });
});

// 验证不展示或提交单集简介。
it("does not render or submit an episode synopsis", async () => {
  const requests = fixture(detail());
  const user = userEvent.setup();
  editor();
  await expandFirst(user);
  await screen.findByLabelText("单集名称");
  expect(screen.queryByLabelText("单集简介")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  expect(requests.find((request) => request.method === "PATCH" && request.url === episodePath)?.body)
    .toEqual({ version: 2, number: 1, name: "来信", duration_seconds: 2700 });
});

// 验证已发布剧集字段及含已发布单集的季锁定但允许新草稿。
it("locks published series fields and seasons with published episodes while permitting new drafts", async () => {
  fixture(detail({ status: "published", seasons: [{ id: "s1", number: 1, episodes: [episode({ status: "published" })] }] }));
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await user.click(screen.getByRole("button", { name: "展开第 1 季" }));
  expect(screen.getByLabelText("剧集名称")).toBeDisabled(); expect(screen.queryByLabelText("海报文件")).not.toBeInTheDocument();
  expect(screen.getByLabelText("季序号")).toBeDisabled(); expect(screen.getByRole("button", { name: "删除本季" })).toBeDisabled();
  expect(screen.getByLabelText("单集名称")).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "添加一集" }));
  expect(screen.getAllByLabelText("单集名称")[1]).toBeEnabled(); expect(screen.getByRole("button", { name: "添加一季" })).toBeEnabled();
});

// 防止仅因父剧集归档就错误锁定所有子项。
// 验证归档剧集字段只读但草稿子项仍可编辑。
it("keeps an archived parent's fields read-only while preserving draft child editing", async () => {
  fixture(detail({ status: "archived" })); const user = userEvent.setup(); editor();
  await screen.findByLabelText("剧集名称");
  await expandFirst(user);
  expect(screen.getByLabelText("剧集名称")).toBeDisabled();
  expect(screen.queryByLabelText("海报文件")).not.toBeInTheDocument();
  expect(screen.getByLabelText("单集名称")).toBeEnabled();
  expect(screen.getByRole("button", { name: "添加一季" })).toBeEnabled();
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  await screen.findByText("单集草稿已保存。");
});

// 防止未保存编辑后仍用过期初始值计算下一个草稿序号。
// 验证新增单集草稿序号跟随当前输入的最大序号。
it("numbers the next unsaved episode after the highest currently entered draft number", async () => {
  fixture(); const user = userEvent.setup(); editor(); await expandFirst(user); await screen.findByLabelText("单集名称");
  await user.click(screen.getByRole("button", { name: "添加一集" }));
  const numbers = screen.getAllByLabelText("集序号");
  await user.clear(numbers[1]); await user.type(numbers[1], "5");
  await user.click(screen.getByRole("button", { name: "添加一集" }));
  expect(screen.getAllByLabelText("集序号")[2]).toHaveValue(6);
});

// 验证单集状态转换后刷新完整层级并重新计算季锁定。
it("reloads the full hierarchy after episode transitions and derives season locks from the result", async () => {
  const requests = fixture(); const user = userEvent.setup(); editor(); await expandFirst(user); await screen.findByLabelText("单集名称");
  await user.click(screen.getByRole("button", { name: "发布单集" }));
  await waitFor(() => expect(screen.getByLabelText("季序号")).toBeDisabled());
  await user.click(screen.getByRole("button", { name: "归档单集" }));
  await waitFor(() => expect(screen.getByLabelText("季序号")).toBeEnabled());
  for (const r of requests.filter((r) => /\/(publish|archive)$/.test(r.url))) expect(requests[requests.indexOf(r) + 1].url).toBe(base);
});

// 验证父级状态转换后刷新失败时锁定所有写入。
it("reloads the parent lifecycle and locks all writes if its follow-up read fails", async () => {
  let reads = 0; const requests = fixture(detail({ status: "published" }), (r) => r.url === base && r.method === "GET" && ++reads > 1 ? json({ error: "offline" }, 503) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await user.click(screen.getByRole("button", { name: "归档剧集" })); await screen.findByRole("alert");
  expect(screen.getByRole("button", { name: "添加一季" })).toBeDisabled(); expect(requests.at(-1)?.url).toBe(base);
});

// 验证增删季与单集草稿时使用最新影响和名称确认。
it("adds and removes season and episode drafts with fresh, name-confirmed deletion scope", async () => {
  const requests = fixture(); const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await expandFirst(user);
  await user.click(screen.getByRole("button", { name: "删除单集" }));
  let dialog = within(await screen.findByRole("dialog")); expect(dialog.getByText("单集：1")).toBeInTheDocument();
  await user.type(dialog.getByLabelText("输入完整内容名称"), "来信"); await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  await waitFor(() => expect(screen.queryByLabelText("单集名称")).not.toBeInTheDocument());
  await user.click(screen.getByRole("button", { name: "删除本季" })); dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByText("季：1")).toBeInTheDocument(); await user.type(dialog.getByLabelText("输入完整内容名称"), "第 1 季"); await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  await waitFor(() => expect(screen.queryByLabelText("季序号")).not.toBeInTheDocument());
  expect(requests.filter((r) => r.method === "DELETE").map((r) => requestJson<{ version: number }>(r).version)).toEqual([2, 4]);
});

// 验证冲突后锁定编辑直到明确重新加载。
it("locks on conflict and only restores editing after an explicit reload", async () => {
  const requests = fixture(detail(), (r) => r.method === "PATCH" ? json({ error: "changed" }, 409) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称"); await expandFirst(user); await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  await screen.findByRole("alert"); expect(screen.getByRole("button", { name: "添加一季" })).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "重新加载" })); await waitFor(() => expect(screen.getByRole("button", { name: "添加一季" })).toBeEnabled());
  expect(requests.filter((r) => r.method === "PATCH")).toHaveLength(1);
});

// 验证认证错误后恢复会话且不重放被拒写入。
it.each([401, 403])("recovers %s without replaying the rejected write", async (status) => {
  const requests = fixture(detail(), (r) => r.method === "PATCH" ? json({ error: "denied" }, status) : undefined);
  const user = userEvent.setup(); render(<App />);
  await user.click(within(await screen.findByRole("row", { name: /长夜航线/ })).getByRole("button", { name: "编辑" }));
  await expandFirst(user);
  await user.click(await screen.findByRole("button", { name: "保存单集草稿" }));
  if (status === 401) await screen.findByRole("heading", { name: "管理员登录" }); else expect(await screen.findByRole("alert")).toHaveTextContent(/重新执行/);
  expect(requests.filter((r) => r.method === "PATCH")).toHaveLength(1);
});

// 验证被拒写入仅在明确重试后使用更新令牌。
it("uses the renewed CSRF token only after an explicit retry of a forbidden write", async () => {
  let token = "session-csrf";
  const requests = fixture(detail(), (r) => {
    if (r.url.endsWith("/session")) return json({ ...session, csrf_token: token });
    if (r.method === "PATCH") return r.headers.get("X-CSRF-Token") === token ? undefined : json({ error: "denied" }, 403);
  });
  const user = userEvent.setup(); render(<App />);
  await user.click(within(await screen.findByRole("row", { name: /长夜航线/ })).getByRole("button", { name: "编辑" }));
  await expandFirst(user);
  token = "renewed-csrf";
  await user.click(await screen.findByRole("button", { name: "保存单集草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(/重新执行/);
  expect(requests.filter((r) => r.method === "PATCH")).toHaveLength(1);
  await user.click(screen.getByRole("button", { name: "保存单集草稿" }));
  await screen.findByText("单集草稿已保存。");
  expect(requests.filter((r) => r.method === "PATCH").map((r) => r.headers.get("X-CSRF-Token"))).toEqual(["session-csrf", "renewed-csrf"]);
});

// 验证从内容列表打开已发布或归档剧集时默认折叠季。
it.each(["published", "archived"] as const)("opens a %s series from the content list with its seasons collapsed", async (status) => {
  fixture(detail({ status }));
  const user = userEvent.setup();
  render(<App />);
  const row = within(await screen.findByRole("row", { name: /长夜航线/ }));
  await user.click(row.getByRole("button", { name: "查看" }));
  expect(await screen.findByRole("heading", { name: "查看剧集" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "展开第 1 季" })).toHaveAttribute("aria-expanded", "false");
});

// 验证从内容类型选择器创建剧集并从列表行删除。
it("opens series creation from the content kind selector and deletion from a list row", async () => {
  const requests = fixture(); const user = userEvent.setup(); render(<App />);
  await user.click(await screen.findByRole("button", { name: /新建内容/ })); await user.selectOptions(screen.getByLabelText("新建内容形态"), "series");
  expect(await screen.findByLabelText("剧集名称")).toHaveValue(""); await user.click(screen.getByRole("button", { name: "返回列表" }));
  await user.click(within(await screen.findByRole("row", { name: /长夜航线/ })).getByRole("button", { name: "永久删除" }));
  const dialog = within(await screen.findByRole("dialog")); expect(dialog.getByText("季：1")).toBeInTheDocument(); expect(dialog.getByText("单集：1")).toBeInTheDocument();
  await user.type(dialog.getByLabelText("输入完整内容名称"), "长夜航线 "); expect(dialog.getByRole("button", { name: "确认永久删除" })).toBeDisabled();
  await user.clear(dialog.getByLabelText("输入完整内容名称")); await user.type(dialog.getByLabelText("输入完整内容名称"), "长夜航线"); await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  await screen.findByRole("heading", { name: "内容管理" }); expect(requests.find((r) => r.method === "DELETE")?.body).toEqual({ version: 3 });
  expect(screen.getByRole("status")).toHaveTextContent("内容及其媒体文件已删除");
});

// 验证无法加载最新层级时禁止删除。
it("does not permit deletion when the fresh hierarchy cannot be loaded", async () => {
  let reads = 0;
  const requests = fixture(detail(), (r) => r.url === base && r.method === "GET" && ++reads > 1 ? json({ error: "unavailable" }, 503) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await user.click(screen.getByRole("button", { name: "永久删除剧集" }));
  await screen.findByRole("alert");
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(requests.some((r) => r.method === "DELETE")).toBe(false);
});

// 验证上传后父级权威版本不一致时停止发布。
it("stops publication if an upload's authoritative parent version differs", async () => {
  let reads = 0; const requests = fixture(detail(), (r) => r.url === base && r.method === "GET" && ++reads > 1 ? json(detail({ version: 99 })) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await expandFirst(user);
  await user.upload(screen.getByLabelText("视频文件"), new File(["v"], "v.mp4", { type: "video/mp4" })); await user.click(screen.getByRole("button", { name: "发布单集" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(/刷新/); expect(requests.some((r) => r.url.endsWith("/publish"))).toBe(false);
});

// 验证编辑器卸载后不继续上传链。
it("does not continue an upload chain after the editor is unmounted", async () => {
  const pending = deferred<Response>(); const requests = fixture(detail(), (r) => r.method === "PATCH" ? pending.promise : undefined);
  const user = userEvent.setup(); const view = editor(); await screen.findByLabelText("剧集名称");
  await expandFirst(user);
  await user.upload(screen.getByLabelText("视频文件"), new File(["v"], "v.mp4", { type: "video/mp4" })); await user.click(screen.getByRole("button", { name: "保存单集草稿" })); view.unmount();
  await act(async () => pending.resolve(json({ series_version: 4, episode: episode({ version: 3 }) })));
  expect(requests.some((r) => r.url.includes("/media/"))).toBe(false);
});

// 发布校验失败不得将已成功的原子上传重新标记为待替换。
// 验证发布校验失败后保留已保存视频并仅重试发布。
it("retains the saved video and retries only publication after a validation failure", async () => {
  const requests = fixture(detail(), (r) => r.url.endsWith("/publish") ? json({ error: "validation", fields: ["video"] }, 422) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("剧集名称");
  await expandFirst(user);
  await user.upload(screen.getByLabelText("视频文件"), new File(["v"], "ready.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "发布单集" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("可播放视频");
  expect(screen.getByRole("link", { name: /已保存视频/ })).toHaveTextContent("ready.mp4");
  expect(screen.queryByText(/待上传：ready/)).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "发布单集" })); await screen.findByRole("alert");
  expect(requests.filter((r) => r.url.includes("/media/"))).toHaveLength(1);
});
