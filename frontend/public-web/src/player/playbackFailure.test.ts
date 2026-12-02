import { afterEach, expect, it, vi } from "vitest";
import { describeMediaFailure, inspectPlaybackSource } from "./playbackFailure";

// 每例结束后移除网络替身与时钟，避免影响其他播放器测试。
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); });

// 浏览器错误只是线索，所有失败说明都来自固定中文文案。
it("describes media errors in Chinese without exposing browser diagnostics", () => {
  expect(describeMediaFailure(2, false).message).toContain("网络");
  expect(describeMediaFailure(3, false).message).toContain("解码");
  expect(describeMediaFailure(4, false).message).toContain("不支持");
  expect(describeMediaFailure(1, false).message).toContain("中断");
  expect(describeMediaFailure(undefined, false).message).toContain("暂时无法播放");
  expect(describeMediaFailure(4, true).message).toContain("网络已断开");
});

// 诊断只请求头部，不缓冲视频，也不缓存用户相关的授权结果。
it.each([200, 206])("probes readable media using same-origin HEAD with status %s", async status => {
  const response = new Response(null, { status });
  const body = vi.spyOn(response, "arrayBuffer");
  const fetch = vi.fn().mockResolvedValue(response); vi.stubGlobal("fetch", fetch);
  expect(await inspectPlaybackSource("/media/video/test.mp4", new AbortController().signal)).toBeNull();
  expect(fetch).toHaveBeenCalledWith(new URL("/media/video/test.mp4", window.location.href).href,
    expect.objectContaining({ method: "HEAD", credentials: "same-origin", cache: "no-store", redirect: "error", signal: expect.any(AbortSignal) }));
  expect(body).not.toHaveBeenCalled();
});

// 404 不能泄露媒体是否私密、被归档或者真实不存在。
it.each([[404, "不存在或暂时无法访问"], [401, "无法访问"], [403, "无法访问"], [500, "服务暂时不可用"], [503, "服务暂时不可用"]])(
  "uses a safe Chinese reason for HTTP %s", async (status, message) => {
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null, { status: Number(status) })));
    expect((await inspectPlaybackSource("/media/test.mp4", new AbortController().signal))?.message).toContain(String(message));
  },
);

// 未受控地址在建立网络连接前拒绝，凭据不能跟随媒体源离开当前站点。
it.each(["https://external.test/media/a.mp4", "/api/admin/session", "data:video/mp4,abc", "//external.test/media/a.mp4"])(
  "does not probe unsafe source %s", async src => {
    const fetch = vi.fn(); vi.stubGlobal("fetch", fetch);
    expect((await inspectPlaybackSource(src, new AbortController().signal))?.kind).toBe("unknown");
    expect(fetch).not.toHaveBeenCalled();
  },
);

// 网络异常不能被误认为编码不兼容，也不把底层错误文本输出给用户。
it("redacts network failures and identifies browser offline status", async () => {
  vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new Error("secret /srv/media")));
  const result = await inspectPlaybackSource("/media/a.mp4", new AbortController().signal);
  expect(result?.kind).toBe("network"); expect(result?.message).not.toMatch(/secret|srv/);
  vi.spyOn(navigator, "onLine", "get").mockReturnValue(false);
  expect((await inspectPlaybackSource("/media/a.mp4", new AbortController().signal))?.kind).toBe("offline");
});

// 超时或外部取消都关闭请求，只有超时向当前页面提供可重试的中文失败说明。
it("bounds probes to five seconds and propagates owner cancellation", async () => {
  vi.useFakeTimers();
  vi.stubGlobal("fetch", vi.fn((_url, options: RequestInit) => new Promise((_resolve, reject) => {
    options.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")), { once: true });
  })));
  const timed = inspectPlaybackSource("/media/a.mp4", new AbortController().signal);
  await vi.advanceTimersByTimeAsync(5000);
  expect((await timed)?.message).toContain("超时");
  const owner = new AbortController();
  const cancelled = inspectPlaybackSource("/media/a.mp4", owner.signal);
  const rejection = expect(cancelled).rejects.toMatchObject({ name: "AbortError" });
  owner.abort(); await rejection;
});
