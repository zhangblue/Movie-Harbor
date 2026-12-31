import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, within, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { clearCsrfToken, setCsrfToken, type JsonValue, type MovieResponse } from "@movie-harbor/api-client";
import { MovieEditor } from "./MovieEditor";
import { PosterPicker } from "./PosterPicker";
import { App } from "../app/App";
import { adminContentItem, adminContentPage, deferred, json, movie, requestFormData, requestJson, session, type Request } from "../test/server";
import { installUploadXhr } from "../test/uploadXhr";
import styles from "../styles.css?raw";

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

// 构造可拦截写入的测试数据和模拟服务，在编辑器测试准备时调用。
function fixture(initial: MovieResponse = movie(), intercept?: (r: Request) => Response | Promise<Response> | undefined) {
  let current = initial;
  const requests: Request[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const r: Request = { url, method: init.method ?? "GET", body: init.body instanceof FormData ? init.body : init.body ? JSON.parse(String(init.body)) as JsonValue : undefined, headers: new Headers(init.headers), credentials: init.credentials };
    requests.push(r);
    const response = intercept?.(r);
    if (response) return response;
    if (url === "/api/admin/session") return json(session);
    if (url === "/api/admin/genres") return json([{ id: "g1", name: "剧情", enabled: true, sort_order: 1 }, { id: "g2", name: "旧题材", enabled: false, sort_order: 2 }]);
    if (url.startsWith("/api/admin/contents") && r.method === "GET") return json(adminContentPage([
      adminContentItem({ id: current.id, name: current.name, status: current.status, version: current.version, created_at: current.created_at, poster_url: current.poster?.url ?? null }),
    ]));
    if (url === "/api/admin/series") return json([]);
    if (url === "/api/admin/movies" && r.method === "GET") return json([current]);
    if (url === "/api/admin/movies" && r.method === "POST") { const body = requestJson<{ name: string; is_private: boolean }>(r); current = movie({ name: body.name, is_private: body.is_private, poster: null, version: 1 }); return json(current, 201); }
    if (url === "/api/admin/movies/movie-1" && r.method === "GET") return json(current);
    if (url === "/api/admin/movies/movie-1/delete-impact") return json({ name: current.name, version: current.version, season_count: 0, episode_count: 0, media_count: Number(!!current.poster) + Number(!!current.video) });
    if (r.method === "PATCH") {
      const body = requestJson<{ name: string; synopsis: string; year: number | null; duration_seconds: number | null; genre_ids: string[]; version: number }>(r);
      current = { ...current, ...body, version: current.version + 1, genres: body.genre_ids.map((id) => ({ id, name: id === "g1" ? "剧情" : "旧题材", enabled: id === "g1" })) };
      return json(current);
    }
    if (url.startsWith("/api/admin/media/")) {
      const slot = url.includes("/poster?") ? "poster" : url.includes("/subtitle?") ? "subtitle" : "video";
      // 模拟字幕移除的响应版本，让后续上传必须使用新的电影版本。
      if (slot === "subtitle" && r.method === "DELETE") {
        current = { ...current, version: current.version + 1, subtitle: null };
        return json({ version: current.version });
      }
      const file = requestFormData(r).get("file") as File;
      current = { ...current, version: current.version + 1, [slot]: { id: `new-${slot}`, url: `/media/new-${slot}`, local_path: `/media/new-${slot}`, original_name: file.name, mime_type: file.type, byte_size: file.size } };
      return json({ ...current[slot], version: current.version });
    }
    if (r.method === "POST") {
      current = { ...current, version: current.version + 1, status: url.endsWith("archive") ? "archived" : url.endsWith("draft") ? "draft" : "published" };
      return json(current);
    }
    if (r.method === "DELETE") return json({ deleted_media_count: Number(!!current.poster) + Number(!!current.video) });
    throw new Error(`Unexpected request ${r.method} ${url}`);
  });
  return requests;
}

// 验证保存中的字幕失败不会回退视频，重试只上传尚未保存的字幕。
it("keeps movie video saved when a following subtitle fails and retries only the subtitle", async () => {
  let rejected = true;
  const requests = fixture(movie(), (r) => r.url.includes("/subtitle?") && rejected
    ? json({ error: "invalid WebVTT", code: "media_content_mismatch" }, 422) : undefined);
  const user = userEvent.setup();
  editor();
  await user.upload(await screen.findByLabelText("视频文件"), new File(["video"], "feature.mp4", { type: "video/mp4" }));
  await user.upload(screen.getByLabelText("字幕文件"), new File(["WEBVTT"], "feature.vtt", { type: "text/vtt" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(await screen.findByRole("link", { name: "已保存视频：feature.mp4" })).toBeInTheDocument();
  expect(await screen.findByText(/视频已保存，字幕可单独重试/)).toBeInTheDocument();
  expect(screen.getByText(/待上传：feature.vtt/)).toBeInTheDocument();
  rejected = false;
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(await screen.findByText("已保存字幕：feature.vtt")).toBeInTheDocument();
  expect(requests.filter((r) => r.url.includes("/api/admin/media/")).map((r) => r.url)).toEqual([
    "/api/admin/media/movies/movie-1/video?version=4",
    "/api/admin/media/movies/movie-1/subtitle?version=5",
    "/api/admin/media/movies/movie-1/subtitle?version=6",
  ]);
});

// 验证电影可独立补传和移除字幕，每次写入沿用最新版本。
it.each([
  ["captions.vtt", "text/vtt", "WEBVTT"],
  ["captions.SSA", "", "[Script Info]"],
  ["captions.ASS", "text/x-ass", "[Script Info]"],
])("adds %s to a saved movie video and removes it with the latest version", async (name, type, contents) => {
  const video = { id: "video", url: "/media/video/ab/ab000000000000000000000000000001.mp4", local_path: "/media/video", original_name: "feature.mp4", mime_type: "video/mp4", byte_size: 6 };
  const requests = fixture(movie({ video }));
  const user = userEvent.setup();
  editor();
  const file = await screen.findByLabelText("字幕文件");
  expect(file).toHaveAttribute("accept", ".vtt,text/vtt,.ssa,text/x-ssa,.ass,text/x-ass");
  await user.upload(file, new File([contents], name, { type }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  await screen.findByText(`已保存字幕：${name}`);
  await user.click(screen.getByRole("button", { name: "移除字幕" }));
  await screen.findByText("尚未上传字幕");
  expect(requests.filter((r) => r.url.includes("/api/admin/media/")).map((r) => [r.method, r.url])).toEqual([
    ["POST", "/api/admin/media/movies/movie-1/subtitle?version=4"],
    ["DELETE", "/api/admin/media/movies/movie-1/subtitle?version=5"],
  ]);
  const upload = requests.find((r) => r.method === "POST" && r.url.includes("/subtitle?"))!;
  expect(requestFormData(upload).get("file")).toMatchObject({ name, size: contents.length });
});

// 验证不支持的格式或空字幕会暂停发布，仍可保存视频草稿。
it.each([["srt", "subtitle"], ["ass", ""]])("blocks publishing a movie with an invalid %s selection until it is canceled", async (extension, contents) => {
  const subtitle = { id: "subtitle", url: "/media/subtitle/0c/0c000000000000000000000000000001.vtt", local_path: "/media/subtitle", original_name: "existing.vtt", mime_type: "text/vtt", byte_size: 6 };
  const requests = fixture(movie({ subtitle }));
  const user = userEvent.setup({ applyAccept: false });
  editor();
  await user.upload(await screen.findByLabelText("视频文件"), new File(["video"], "feature.mp4", { type: "video/mp4" }));
  await user.upload(await screen.findByLabelText("字幕文件"), new File([contents], `replacement.${extension}`));
  expect(await screen.findByRole("alert")).toHaveTextContent(/\.vtt.*\.ssa.*\.ass/);
  expect(screen.getByText("已保存字幕：existing.vtt")).toBeInTheDocument();
  expect(screen.queryByText(/待上传：replacement/)).not.toBeInTheDocument();
  const publish = screen.getByRole<HTMLButtonElement>("button", { name: "发布" });
  // 直接触发表单提交事件，确认提交处理器自身也会拒绝发布意图。
  await act(async () => { fireEvent(publish.form!, new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: publish })); });
  expect(requests.filter((r) => r.method !== "GET")).toHaveLength(0);
  expect(publish).toBeDisabled();

  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  await screen.findByRole("link", { name: "已保存视频：feature.mp4" });
  expect(screen.getByRole("alert")).toHaveTextContent(/\.vtt.*\.ssa.*\.ass/);
  expect(publish).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "取消选择" }));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(publish).toBeEnabled();
  await user.click(publish);
  await screen.findByRole("button", { name: "归档" });
  expect(screen.getByText("已保存字幕：existing.vtt")).toBeInTheDocument();
  expect(requests.filter((r) => r.url.includes("/api/admin/media/")).map((r) => r.url)).toEqual([
    "/api/admin/media/movies/movie-1/video?version=4",
  ]);
});

// 验证非草稿内容仍可走管理员下载入口，媒体播放链接保持原地址。
it.each([
  ["published", "vtt", "text/vtt"],
  ["archived", "ssa", "text/x-ssa"],
  ["published", "ass", "text/x-ass"],
] as const)("offers admin downloads for a %s movie with %s subtitles without enabling writes", async (status, extension, mimeType) => {
  const videoUrl = "/media/video/ab/ab000000000000000000000000000001.mp4";
  const subtitleKey = `subtitle/0c/0c000000000000000000000000000001.${extension}`;
  const subtitleUrl = `/media/${subtitleKey}`;
  fixture(movie({
    status,
    video: { id: "video", url: videoUrl, local_path: videoUrl, original_name: "原视频.mp4", mime_type: "video/mp4", byte_size: 6 },
    subtitle: { id: "subtitle", url: subtitleUrl, local_path: subtitleUrl, original_name: `字幕.${extension}`, mime_type: mimeType, byte_size: 8 },
  }));
  editor();
  expect(await screen.findByRole("link", { name: "下载视频" })).toHaveAttribute("href", "/media/download/video/ab/ab000000000000000000000000000001.mp4");
  expect(screen.getByRole("link", { name: "已保存视频：原视频.mp4" })).toHaveAttribute("href", videoUrl);
  expect(screen.getByRole("link", { name: "下载字幕" })).toHaveAttribute("href", `/media/download/${subtitleKey}`);
  expect(screen.queryByLabelText("字幕文件")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "移除字幕" })).not.toBeInTheDocument();
});
// 测试执行前准备隔离状态，避免用例互相影响。
beforeEach(() => {
  stateUpdateGuard.afterUnmount = false;
  stateUpdateGuard.violation.mockClear();
  setCsrfToken("session-csrf");
  let next = 0;
  vi.stubGlobal("URL", Object.assign(URL, { createObjectURL: vi.fn(() => `blob:preview-${++next}`), revokeObjectURL: vi.fn() }));
  installUploadXhr();
});
// 测试执行后清理组件及模拟状态，避免影响后续用例。
afterEach(() => { cleanup(); clearCsrfToken(); vi.unstubAllGlobals(); });
// 渲染待测编辑器，在编辑器测试启动时调用。
function editor(id: string | null = "movie-1") {
  return render(<><style>{styles}</style><MovieEditor movieId={id} onBack={() => {}} onExpired={() => {}} /></>);
}

// 防止默认私密、忽略所选范围或创建后重置范围。
// 验证创建电影时保存所选访问范围并以只读方式显示。
it.each([false, true])("creates a movie with selected privacy %s and shows the saved scope read-only", async (isPrivate) => {
  const requests = fixture();
  const user = userEvent.setup();
  editor(null);
  const selector = await screen.findByRole("group", { name: "访问范围" });
  expect(within(selector).getByRole("radio", { name: /^公开/ })).toBeChecked();
  expect(within(selector).getByRole("radio", { name: /^私密/ })).not.toBeChecked();
  expect(screen.getByText("仅登录后的普通用户可查看")).toBeInTheDocument();
  if (isPrivate) await user.click(within(selector).getByRole("radio", { name: /^私密/ }));
  await user.type(screen.getByLabelText("名称"), "新建电影");
  await user.click(screen.getByRole("button", { name: "创建草稿" }));
  await screen.findByRole("button", { name: "保存草稿" });
  expect(requests.find((request) => request.url === "/api/admin/movies" && request.method === "POST")!.body)
    .toEqual({ name: "新建电影", is_private: isPrivate });
  expect(screen.getByRole("radio", { name: isPrivate ? /^私密/ : /^公开/ })).toBeChecked();
  expect(screen.getByRole("radio", { name: /^私密/ })).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  const patch = requests.find((request) => request.method === "PATCH")!;
  expect(patch.body).not.toHaveProperty("is_private");
  expect(requests.some((request) => request.url.endsWith("/privacy"))).toBe(false);
});

// 验证各生命周期的电影访问范围只读展示。
it.each(["draft", "published", "archived"] as const)("shows existing %s movie privacy without enabling an editor write", async (status) => {
  fixture(movie({ status, is_private: true }));
  editor();
  const selector = await screen.findByRole("group", { name: "访问范围" });
  expect(within(selector).getByRole("radio", { name: /^私密/ })).toBeChecked();
  within(selector).getAllByRole("radio").forEach((radio) => expect(radio).toBeDisabled());
});

// 检查字段缺失或越界、时长转换丢失精度以及错误选择已停用题材。
// 验证加载草稿字段并保留已停用的关联题材。
it("loads bounded draft fields and retains existing inactive genres", async () => {
  fixture(movie({ genres: [{ id: "g2", name: "旧题材", enabled: false }] }));
  editor();
  expect(await screen.findByLabelText("名称")).toHaveValue("潮汐尽头");
  expect(screen.getByLabelText("时长（分钟）")).toHaveValue(120);
  expect(getComputedStyle(screen.getByLabelText("名称").parentElement!).width).toBe("290px");
  expect(getComputedStyle(screen.getByLabelText("年份").parentElement!).width).toBe("145px");
  expect(screen.getByRole("option", { name: /旧题材/ })).toBeDisabled();
  expect(screen.getByRole("option", { name: /旧题材/ })).toHaveProperty("selected", true);
});

// 验证仅为已保存的视频显示实际路径。
it("shows the persisted video path without inventing one for an upload", async () => {
  fixture(movie({ video: {
    id: "video-1", url: "/media/video/ab/ab000000000000000000000000000001.mp4",
    local_path: "/media/video/ab/ab000000000000000000000000000001.mp4",
    original_name: "feature.mp4", mime_type: "video/mp4", byte_size: 12,
  } }));
  editor();
  expect(await screen.findByText("/media/video/ab/ab000000000000000000000000000001.mp4")).toBeInTheDocument();
  expect(screen.getByText("本地存储路径：")).toBeInTheDocument();
});

// 检查海报点击、取消选择和预览地址的释放时机。
// 验证立即预览替换、允许取消并在不再使用时释放地址。
it("previews replacement immediately, preserves cancellation, and releases URLs only when unused", async () => {
  fixture(); const user = userEvent.setup(); const view = editor();
  const button = await screen.findByRole("button", { name: "选择或替换海报" });
  const input = screen.getByLabelText("海报文件");
  const clicked = vi.spyOn(input, "click");
  await user.click(button); expect(clicked).toHaveBeenCalled();
  fireEvent.change(input, { target: { files: [] } });
  expect(screen.getByRole("img", { name: "当前海报预览" })).toHaveAttribute("src", "/media/poster.webp");
  await user.upload(input, new File(["one"], "one.png", { type: "image/png" }));
  expect(screen.getByRole("img", { name: "当前海报预览" })).toHaveAttribute("src", "blob:preview-1");
  fireEvent.change(input, { target: { files: [] } });
  fireEvent.load(screen.getByRole("img", { name: "当前海报预览" }));
  expect(URL.revokeObjectURL).not.toHaveBeenCalled();
  await user.upload(input, new File(["two"], "two.png", { type: "image/png" }));
  expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:preview-1");
  expect(URL.revokeObjectURL).not.toHaveBeenCalledWith("blob:preview-2");
  view.unmount(); expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:preview-2");
});

// 验证先保存字段和题材，再按返回版本依次上传海报和视频。
it("saves fields and genres before atomically uploading poster then video with returned versions", async () => {
  const requests = fixture(); const user = userEvent.setup(); editor();
  await screen.findByLabelText("名称");
  await user.clear(screen.getByLabelText("名称")); await user.type(screen.getByLabelText("名称"), "新电影");
  await user.selectOptions(screen.getByLabelText("题材"), "g1");
  await user.upload(screen.getByLabelText("海报文件"), new File(["poster"], "new.png", { type: "image/png" }));
  await user.upload(screen.getByLabelText("视频文件"), new File(["video"], "new.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  await screen.findByText("草稿已保存。");
  const writes = requests.filter((r) => r.method !== "GET");
  expect(writes.map((r) => [r.method, r.url])).toEqual([["PATCH", "/api/admin/movies/movie-1"], ["POST", "/api/admin/media/movies/movie-1/poster?version=4"], ["POST", "/api/admin/media/movies/movie-1/video?version=5"]]);
  expect(writes[0].body).toEqual({ version: 3, name: "新电影", synopsis: "海上故事", year: 2026, duration_seconds: 7200, genre_ids: ["g1"] });
  expect((requestFormData(writes[1]).get("file") as File).name).toBe("new.png");
  expect(writes[2].headers.get("X-CSRF-Token")).toBe("session-csrf");
  expect(screen.getByRole("img", { name: "当前海报预览" })).toHaveAttribute("src", "/media/new-poster");
  expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:preview-1");
});

// 验证视频上传进度单调更新、进入处理状态并在成功后清除。
it("shows monotonic movie video progress through server processing and clears it on success", async () => {
  const uploads = installUploadXhr({ manual: true });
  fixture();
  const user = userEvent.setup();
  editor();
  await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("视频文件"), new File(["video"], "feature.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));

  let current!: ReturnType<typeof uploads.next>;
  await waitFor(() => { current = uploads.next(); });
  act(() => current.progress(68, 100));
  expect(screen.getByText("68%")).toBeInTheDocument();
  act(() => current.progress(50, 100));
  expect(screen.getByText("68%")).toBeInTheDocument();

  act(() => current.finishUpload());
  expect(screen.getByText("上传完成，正在校验并保存…")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "保存草稿" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "发布" })).toBeDisabled();
  expect(screen.getByLabelText("视频文件")).toBeDisabled();

  await act(async () => { await current.respondFromFetch(); });
  expect(await screen.findByRole("link", { name: "已保存视频：feature.mp4" })).toBeInTheDocument();
  expect(screen.queryByRole("progressbar", { name: "视频上传进度" })).not.toBeInTheDocument();
  expect(screen.queryByText(/待上传：feature.mp4/)).not.toBeInTheDocument();
});

// 验证空间不足时清除进度、保留待传文件和原视频链接。
it("clears failed movie video progress but preserves its pending retry file", async () => {
  const oldVideo = { id: "old", url: "/media/old", local_path: "/media/old", original_name: "old.mp4", mime_type: "video/mp4", byte_size: 3 };
  const uploads = installUploadXhr({ manual: true });
  fixture(movie({ video: oldVideo }), (r) => r.url.includes("/video?")
    ? json({ error: "upload failed", code: "storage_space_low" }, 507)
    : undefined);
  const user = userEvent.setup();
  editor();
  await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("视频文件"), new File(["bad"], "broken.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));

  let current!: ReturnType<typeof uploads.next>;
  await waitFor(() => { current = uploads.next(); });
  act(() => current.progress(68, 100));
  expect(screen.getByText("68%")).toBeInTheDocument();
  act(() => current.finishUpload());
  await act(async () => { await current.respondFromFetch(); });

  expect(await screen.findByRole("alert")).toHaveTextContent("媒体卷空间不足，请释放空间后重试。");
  expect(screen.queryByRole("progressbar", { name: "视频上传进度" })).not.toBeInTheDocument();
  expect(screen.getByText(/待上传：broken.mp4/)).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "已保存视频：old.mp4" })).toHaveAttribute("href", "/media/old");
});

// 验证卸载后上传事件不再更新电影状态。
it("does not update movie state when upload events arrive after unmount", async () => {
  const uploads = installUploadXhr({ manual: true });
  fixture();
  const user = userEvent.setup();
  const view = editor();
  await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("视频文件"), new File(["video"], "feature.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));

  let current!: ReturnType<typeof uploads.next>;
  await waitFor(() => { current = uploads.next(); });
  view.unmount();
  stateUpdateGuard.afterUnmount = true;

  await act(async () => {
    current.progress(68, 100);
    current.networkError();
    await Promise.resolve();
  });
  expect(stateUpdateGuard.violation).not.toHaveBeenCalled();
});

// 验证同步替换失败时保留旧媒体与待上传选择。
it("preserves old media and pending selection after a synchronous replacement failure", async () => {
  let failed = true;
  const requests = fixture(movie(), (r) => r.url.includes("/media/") && failed ? json({ error: "replacement failed", code: "media_replace_failed" }, 500) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["pic"], "retry.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("替换失败，原媒体文件已保留，请检查媒体目录权限后重试。");
  expect(screen.getByRole("link", { name: /已保存海报/ })).toHaveAttribute("href", "/media/poster.webp");
  expect(screen.getByText(/待上传：retry.png/)).toBeInTheDocument();
  expect(URL.revokeObjectURL).not.toHaveBeenCalled();
  failed = false; await user.click(screen.getByRole("button", { name: "保存草稿" }));
  await screen.findByText("草稿已保存。");
  expect(requests.filter((r) => r.url.includes("/media/")).map((r) => r.url)).toEqual(["/api/admin/media/movies/movie-1/poster?version=4", "/api/admin/media/movies/movie-1/poster?version=5"]);
});

// 验证替换结果未知时提示重新读取版本及媒体，页面只提交用户触发的一次上传。
it("requires checking the saved movie before retrying an uncertain video replacement", async () => {
  const requests = fixture(movie(), (request) => request.url.includes("/video?")
    ? json({ error: "media replacement result unknown", code: "media_replace_outcome_unknown" }, 500)
    : undefined);
  const user = userEvent.setup();
  editor();
  await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("视频文件"), new File(["video"], "feature.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("媒体替换结果未知，请重新读取内容版本和已保存的媒体后再决定是否重试。");
  expect(requests.filter((request) => request.url.includes("/video?"))).toHaveLength(1);
});

// 验证媒体内容不匹配时显示本地化提示。
it("shows a localized upload message for a media content mismatch", async () => {
  fixture(movie(), (r) => r.url.includes("/media/")
    ? json({ error: "media content does not match its declared type", code: "media_content_mismatch" }, 415)
    : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["not an image"], "broken.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("上传失败：文件内容与声明的类型不匹配，请确认文件格式正确且未损坏。");
});

// 验证已发布或归档电影的字段与媒体均只读。
it.each(["published", "archived"] as const)("keeps all %s fields and media read-only", async (status) => {
  fixture(movie({ status })); editor(); await screen.findByLabelText("名称");
  for (const label of ["名称", "年份", "时长（分钟）", "简介", "题材"]) expect(screen.getByLabelText(label)).toBeDisabled();
  expect(screen.queryByLabelText("海报文件")).not.toBeInTheDocument();
  expect(screen.queryByLabelText("视频文件")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "保存草稿" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "选择或替换海报" })).not.toBeInTheDocument();
});

// 验证发布校验失败时展示字段且保留草稿。
it("shows structured publish validation without losing the draft", async () => {
  fixture(movie(), (r) => r.url.endsWith("/publish") ? json({ error: "movie validation failed", fields: ["name", "poster", "video"] }, 422) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.click(screen.getByRole("button", { name: "发布" }));
  const errors = await screen.findByRole("alert");
  expect(within(errors).getAllByRole("listitem").map((x) => x.textContent)).toEqual(["名称", "可播放视频"]);
  expect(errors).not.toHaveTextContent("海报");
  expect(screen.getByLabelText("名称")).toBeEnabled();
});

// 在首帧提交时模拟图片立即失败，确认初始化不会抹掉错误，也不会把错误带给新地址。
it("keeps an immediate poster failure until the preview source changes", () => {
  const poster = movie().poster!;
  const props = { onSelect: vi.fn(), file: null, readOnly: false, disabled: false };
  // 容器 ref 在 DOM 已挂载、被动副作用执行前触发，稳定覆盖快速加载失败的顺序。
  function failOnMount(container: HTMLDivElement | null) {
    container?.querySelector("img")?.dispatchEvent(new Event("error"));
  }
  const { rerender } = render(<div ref={failOnMount}><PosterPicker {...props} current={poster} /></div>);
  expect(document.querySelector(".poster-blank")).toHaveAttribute("aria-hidden", "true");
  expect(screen.queryByRole("img", { name: "当前海报预览" })).not.toBeInTheDocument();
  expect(screen.queryByText("点击替换海报")).not.toBeInTheDocument();

  rerender(<div ref={failOnMount}><PosterPicker {...props} current={{ ...poster, url: "/media/new.webp" }} /></div>);
  expect(screen.getByRole("img", { name: "当前海报预览" })).toHaveAttribute("src", "/media/new.webp");
  expect(screen.getByText("点击替换海报")).toBeInTheDocument();
});

// 验证空海报和预览失败均使用无障碍隐藏的占位图。
it("uses the same aria-hidden blank poster for an empty or failed preview", async () => {
  fixture(movie({ poster: null }));
  editor();
  await screen.findByLabelText("名称");
  expect(document.querySelector(".poster-blank")).toHaveAttribute("aria-hidden", "true");
  expect(screen.queryByText("选择海报")).not.toBeInTheDocument();

  cleanup();
  fixture(movie());
  editor();
  const image = await screen.findByRole("img", { name: "当前海报预览" });
  // 图片错误会触发 React 更新，等待提交后再检查占位和原图移除。
  await act(async () => { fireEvent.error(image); });
  expect(document.querySelector(".poster-blank")).toHaveAttribute("aria-hidden", "true");
  expect(screen.queryByRole("img", { name: "当前海报预览" })).not.toBeInTheDocument();
});

// 验证发布、归档及转草稿后重新加载权威详情。
it("reloads authoritative details after publish, archive and return to draft", async () => {
  const requests = fixture(); const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  for (const action of ["发布", "归档", "转为草稿"]) { await user.click(screen.getByRole("button", { name: action })); await waitFor(() => expect(requests.at(-1)?.method).toBe("GET")); }
  await waitFor(() => expect(screen.getByLabelText("名称")).toBeEnabled());
  const transitions = requests.filter((r) => /\/(publish|archive|draft)$/.test(r.url));
  expect(transitions.map((r) => requestJson<{ version: number }>(r).version)).toEqual([4, 5, 6]);
  for (const r of transitions) expect(requests[requests.indexOf(r) + 1].url).toBe("/api/admin/movies/movie-1");
});

// 验证从内容入口创建并打开具名电影草稿。
it("creates a named draft first and opens it from the App content entry", async () => {
  const requests = fixture(); const user = userEvent.setup(); render(<App />);
  await user.click(await screen.findByRole("button", { name: /新建内容/ }));
  await user.type(await screen.findByLabelText("名称"), "新片");
  await user.click(screen.getByRole("button", { name: "创建草稿" }));
  await screen.findByRole("button", { name: "保存草稿" });
  expect(requests.find((r) => r.method === "POST")?.body).toEqual({ name: "新片", is_private: false });
  await user.click(screen.getByRole("button", { name: "返回列表" }));
  await user.click(within(await screen.findByRole("row", { name: /新片/ })).getByRole("button", { name: "编辑" }));
  expect(await screen.findByLabelText("名称")).toHaveValue("新片");
});

// 验证版本冲突后锁定写入直到明确刷新。
it("locks stale writes after 409 and explicitly refreshes before retrying", async () => {
  let failed = true; const requests = fixture(movie(), (r) => r.method === "PATCH" && failed ? json({ error: "conflict" }, 409) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(/刷新/);
  expect(screen.getByRole("button", { name: "保存草稿" })).toBeDisabled();
  expect(requests.filter((r) => r.method === "PATCH")).toHaveLength(1);
  failed = false; await user.click(screen.getByRole("button", { name: "重新加载" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "保存草稿" })).toBeEnabled());
});

// 验证写入返回认证错误时恢复会话且不重放。
it.each([401, 403])("handles write %s through session recovery without replay", async (code) => {
  let token = "session-csrf";
  const requests = fixture(movie(), (r) => r.method === "PATCH" ? json({ error: "denied" }, code) : r.url.endsWith("/session") ? json({ ...session, csrf_token: token }) : undefined);
  const user = userEvent.setup(); render(<App />);
  await user.click(within(await screen.findByRole("row", { name: /潮汐/ })).getByRole("button", { name: "编辑" }));
  await screen.findByLabelText("名称"); token = "renewed";
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  if (code === 401) await screen.findByRole("heading", { name: "管理员登录" });
  else { expect(await screen.findByRole("alert")).toHaveTextContent(/重新执行/); await user.click(screen.getByRole("button", { name: "保存草稿" })); await screen.findByRole("alert"); }
  expect(requests.filter((r) => r.method === "PATCH").map((r) => r.headers.get("X-CSRF-Token"))).toEqual(code === 401 ? ["session-csrf"] : ["session-csrf", "renewed"]);
});

// 验证保存期间保留待处理预览并在刷新隐藏后释放。
it("keeps pending preview alive during save and releases it when a refresh hides it", async () => {
  const pending = deferred<Response>(); const requests = fixture(movie(), (r) => r.method === "PATCH" ? pending.promise : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["p"], "p.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(URL.revokeObjectURL).not.toHaveBeenCalled();
  await act(async () => pending.resolve(json({ error: "conflict" }, 409)));
  await user.click(screen.getByRole("button", { name: "重新加载" }));
  await waitFor(() => expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:preview-1"));
  expect(requests.filter((r) => r.method === "PATCH")).toHaveLength(1);
});

// 防止依据过期数据删除、模糊匹配名称或跳过影响查询。
// 验证删除前获取最新影响并要求准确名称与版本。
it("fetches fresh deletion scope and requires the exact server name and version", async () => {
  const requests = fixture(movie(), (r) => r.url === "/api/admin/movies/movie-1/delete-impact"
    ? json({ name: "最新名称", version: 9, season_count: 0, episode_count: 0, media_count: 2 }) : undefined);
  const user = userEvent.setup(); render(<App />);
  await user.click(within(await screen.findByRole("row", { name: /潮汐/ })).getByRole("button", { name: "编辑" }));
  await user.click(await screen.findByRole("button", { name: "永久删除" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除电影" }));
  expect(dialog.getByText(/季：0/)).toBeInTheDocument(); expect(dialog.getByText(/单集：0/)).toBeInTheDocument();
  expect(dialog.getByText("媒体文件：2")).toBeInTheDocument();
  expect(dialog.queryByText(/独占媒体|共享媒体|自动重试/)).not.toBeInTheDocument();
  expect(dialog.getByText(/不可恢复/)).toBeInTheDocument();
  await user.type(dialog.getByLabelText("输入完整内容名称"), "最新名称 ");
  expect(dialog.getByRole("button", { name: "确认永久删除" })).toBeDisabled();
  await user.clear(dialog.getByLabelText("输入完整内容名称")); await user.type(dialog.getByLabelText("输入完整内容名称"), "最新名称");
  await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  await screen.findByRole("heading", { name: "内容管理" });
  expect(screen.getByRole("status")).toHaveTextContent("内容及其媒体文件已删除");
  expect(requests.find((r) => r.method === "DELETE")?.body).toEqual({ version: 9 });
});

// 验证媒体同步删除失败时保留确认框及输入。
it("keeps the deletion dialog and exact confirmation after synchronous media deletion fails", async () => {
  const requests = fixture(movie(), (r) => r.method === "DELETE"
    ? json({ error: "media deletion failed", code: "media_delete_failed" }, 500)
    : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.click(screen.getByRole("button", { name: "永久删除" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除电影" }));
  await user.type(dialog.getByLabelText("输入完整内容名称"), "潮汐尽头");
  await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("删除失败，内容和媒体文件已保留，请检查媒体目录权限后重试。");
  expect(dialog.getByLabelText("输入完整内容名称")).toHaveValue("潮汐尽头");
  expect(requests.filter((r) => r.method === "DELETE")).toHaveLength(1);
});

// 验证删除已提交但收尾失败时返回列表并警告。
it("coordinates a committed deletion finalization failure as deleted and warns on the list", async () => {
  let committed = false;
  const requests = fixture(movie(), (r) => {
    if (r.method === "DELETE") {
      committed = true;
      return json({ error: "media deletion finalization failed", code: "media_delete_finalization_failed" }, 500);
    }
    if (committed && r.url.startsWith("/api/admin/contents") && r.method === "GET") return json(adminContentPage([]));
  });
  const user = userEvent.setup(); render(<App />);
  await user.click(within(await screen.findByRole("row", { name: /潮汐/ })).getByRole("button", { name: "编辑" }));
  await user.click(await screen.findByRole("button", { name: "永久删除" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除电影" }));
  await user.type(dialog.getByLabelText("输入完整内容名称"), "潮汐尽头");
  await user.click(dialog.getByRole("button", { name: "确认永久删除" }));
  expect(await screen.findByRole("heading", { name: "内容管理" })).toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent("内容已删除，但媒体文件清理未完成。请检查媒体目录权限并重启服务，系统将在启动时继续恢复。");
  expect(screen.queryByRole("dialog", { name: "永久删除电影" })).not.toBeInTheDocument();
  expect(requests.filter((r) => r.method === "DELETE")).toHaveLength(1);
});

// 验证替换已提交但收尾失败时刷新详情并警告。
it("reloads committed replacement state and warns when finalization fails", async () => {
  let committed = false;
  const authoritative = movie({ version: 5, poster: { id: "new-poster", url: "/media/new-poster", local_path: "/media/new-poster", original_name: "new.png", mime_type: "image/png", byte_size: 3 } });
  fixture(movie(), (r) => {
    if (r.url.includes("/media/") && r.method === "POST") {
      committed = true;
      return json({ error: "media replacement finalization failed", code: "media_replace_finalization_failed" }, 500);
    }
    if (committed && r.url === "/api/admin/movies/movie-1" && r.method === "GET") return json(authoritative);
  });
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["new"], "new.png", { type: "image/png" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("媒体已更新，但媒体存储收尾未完成。系统将在服务下次启动时继续恢复，请稍后刷新确认。");
  expect(screen.getByRole("link", { name: /已保存海报/ })).toHaveAttribute("href", "/media/new-poster");
  expect(screen.queryByText(/待上传：new.png/)).not.toBeInTheDocument();
});

// 验证视频尚未上传时只清除已提交的海报。
it("clears only the committed poster when video upload has not started", async () => {
  let committed = false;
  const authoritative = movie({ version: 5, poster: { id: "new-poster", url: "/media/new-poster", local_path: "/media/new-poster", original_name: "new.png", mime_type: "image/png", byte_size: 3 } });
  const requests = fixture(movie(), (r) => {
    if (r.url.includes("/poster?") && r.method === "POST") {
      committed = true;
      return json({ error: "media replacement finalization failed", code: "media_replace_finalization_failed" }, 500);
    }
    if (committed && r.url === "/api/admin/movies/movie-1" && r.method === "GET") return json(authoritative);
  });
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["new"], "new.png", { type: "image/png" }));
  await user.upload(screen.getByLabelText("视频文件"), new File(["video"], "later.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  await screen.findByRole("alert");
  expect(screen.queryByText(/待上传：new.png/)).not.toBeInTheDocument();
  expect(screen.getByText(/待上传：later.mp4/)).toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent("媒体已更新，但媒体存储收尾未完成。系统将在服务下次启动时继续恢复，请稍后刷新确认。");
  expect(requests.filter((r) => r.url.includes("/api/admin/media/")).map((r) => r.url)).toEqual(["/api/admin/media/movies/movie-1/poster?version=4"]);
});

// 验证删除影响读取失败时禁止删除。
it("does not permit deletion when the fresh impact detail cannot be loaded", async () => {
  const requests = fixture(movie(), (r) => r.url === "/api/admin/movies/movie-1/delete-impact" ? json({ error: "unavailable" }, 503) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.click(screen.getByRole("button", { name: "永久删除" }));
  await screen.findByRole("alert");
  expect(screen.queryByRole("button", { name: "确认永久删除" })).not.toBeInTheDocument();
  expect(requests.some((r) => r.method === "DELETE")).toBe(false);
});

// 上传与重新读取之间发生外部编辑时，不得静默将其版本用于下一次写入。
// 验证上传后检测到并发变更时停止剩余上传。
it("stops the remaining upload when the authoritative detail changed concurrently", async () => {
  let reads = 0;
  const requests = fixture(movie(), (r) => r.url === "/api/admin/movies/movie-1" && r.method === "GET" && ++reads > 1 ? json(movie({ version: 20, name: "另一位编辑修改" })) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["p"], "p.png", { type: "image/png" }));
  await user.upload(screen.getByLabelText("视频文件"), new File(["v"], "v.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(/刷新/);
  expect(requests.filter((r) => r.url.includes("/media/")).map((r) => r.url)).toEqual(["/api/admin/media/movies/movie-1/poster?version=4"]);
  expect(screen.getByRole("button", { name: "保存草稿" })).toBeDisabled();
});

// 验证视频上传失败时保留已成功保存的海报。
it("preserves a successfully saved poster when the following video upload fails", async () => {
  let failed = true;
  const requests = fixture(movie(), (r) => r.url.includes("/video?") && failed ? json({ error: "video interrupted" }, 500) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.upload(screen.getByLabelText("海报文件"), new File(["p"], "p.png", { type: "image/png" }));
  await user.upload(screen.getByLabelText("视频文件"), new File(["v"], "v.mp4", { type: "video/mp4" }));
  await user.click(screen.getByRole("button", { name: "保存草稿" }));
  await screen.findByRole("alert");
  expect(screen.getByRole("img", { name: "当前海报预览" })).toHaveAttribute("src", "/media/new-poster");
  expect(screen.getByText(/待上传：v.mp4/)).toBeInTheDocument();
  expect(screen.queryByText(/待上传：p.png/)).not.toBeInTheDocument();
  failed = false; await user.click(screen.getByRole("button", { name: "保存草稿" })); await screen.findByText("草稿已保存。");
  expect(requests.filter((r) => r.url.includes("/media/")).map((r) => r.url)).toEqual(["/api/admin/media/movies/movie-1/poster?version=4", "/api/admin/media/movies/movie-1/video?version=5", "/api/admin/media/movies/movie-1/video?version=6"]);
});

// 验证列表删除入口加载最新详情且取消时不写入。
it("opens the list deletion entry with a fresh server detail and allows cancel without a write", async () => {
  const requests = fixture(); const user = userEvent.setup(); render(<App />);
  await user.click(within(await screen.findByRole("row", { name: /潮汐/ })).getByRole("button", { name: "永久删除" }));
  const dialog = within(await screen.findByRole("dialog", { name: "永久删除电影" }));
  expect(dialog.getByText("媒体文件：1")).toBeInTheDocument();
  expect(requests.some((r) => r.url === "/api/admin/movies/movie-1/delete-impact" && r.method === "GET")).toBe(true);
  await user.click(dialog.getByRole("button", { name: "取消" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(requests.some((r) => r.method !== "GET")).toBe(false);
});

// 验证状态转换成功但详情刷新失败时锁定操作。
it("locks lifecycle actions when a successful transition's detail reload fails", async () => {
  let reads = 0;
  const requests = fixture(movie({ status: "archived" }), (r) => r.url === "/api/admin/movies/movie-1" && r.method === "GET" && ++reads > 1 ? json({ error: "unavailable" }, 503) : undefined);
  const user = userEvent.setup(); editor(); await screen.findByLabelText("名称");
  await user.click(screen.getByRole("button", { name: "原样发布" }));
  await screen.findByRole("alert");
  expect(screen.getByRole("button", { name: "原样发布" })).toBeDisabled();
  expect(requests.filter((r) => r.method === "POST")).toHaveLength(1);
});

// 已发布电影可独立补录评分，保存时只写展示资料与当前版本。
it("allows editing screen info without changing published movie fields", async () => {
  const info = { douban_rating: 8.7, directors: ["甲导演"], writers: [], cast: [{ name: "乙演员", character: "主角" }], credit_photos: { "乙演员": "https://example.com/photo.jpg" }, douban_url: null, credits_source_url: null };
  const recorded: Request[] = [];
  fixture(movie({ status: "published", version: 7, screen_info: info }), (request) => {
    if (request.method !== "PATCH") return undefined;
    recorded.push(request);
    return json(movie({ status: "published", version: 8, screen_info: { ...info, douban_rating: 9.0 } }));
  });
  render(<MovieEditor movieId="movie-1" onBack={() => {}} onExpired={() => {}} />);
  const rating = await screen.findByRole("spinbutton", { name: "豆瓣评分" });
  expect(rating).toHaveValue(8.7);
  expect(screen.getByRole("textbox", { name: "名称" })).toBeDisabled();
  fireEvent.change(rating, { target: { value: "9.0" } });
  fireEvent.click(screen.getByRole("button", { name: "保存评分和演职人员" }));
  await screen.findByText("评分和演职人员已保存。");
  expect(recorded.map((request) => request.body)).toEqual([{ version: 7, screen_info: { ...info, douban_rating: 9 } }]);
});

it("creates a movie with personnel from the initially collapsed module", async () => {
  const requests = fixture();
  const user = userEvent.setup();
  editor(null);
  const disclosure = await screen.findByText("演职人员（选填）", { selector: "summary" });
  expect(disclosure.closest("details")).not.toHaveAttribute("open");
  await user.click(disclosure);
  await user.click(screen.getByRole("button", { name: "添加导演" }));
  await user.type(screen.getByRole("textbox", { name: "导演 1 姓名" }), "甲导演");
  expect(disclosure.closest("details")?.querySelector('input[type="file"], img')).toBeNull();
  await user.click(disclosure);
  await user.click(disclosure);
  expect(screen.getByRole("textbox", { name: "导演 1 姓名" })).toHaveValue("甲导演");
  await user.type(screen.getByRole("textbox", { name: "名称" }), "测试影片");
  await user.click(screen.getByRole("button", { name: "创建草稿" }));
  await screen.findByRole("button", { name: "保存草稿" });
  expect(requests.find((request) => request.url === "/api/admin/movies" && request.method === "POST")?.body)
    .toMatchObject({ name: "测试影片", screen_info: { directors: ["甲导演"], credit_photos: {} } });
});
