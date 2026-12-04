import type { CatalogCard, CatalogFacets, CatalogPage, JsonValue, MovieDetail, SeriesDetail } from "@movie-harbor/api-client";
import { vi } from "vitest";

export const movieCard: CatalogCard = {
  is_private: false,
  id: "movie-1", kind: "movie", name: "远方来信", year: 2024,
  poster_url: "/media/poster-1", published_at: "2026-09-01T00:00:00Z",
  genres: [{ id: "g1", name: "剧情" }, { id: "g2", name: "冒险" }, { id: "g3", name: "悬疑" }], genre_count: 4,
};
export const seriesCard: CatalogCard = {
  is_private: false,
  id: "series-1", kind: "series", name: "群星之间", year: 2025,
  poster_url: "/media/poster-2", published_at: "2026-09-02T00:00:00Z",
  genres: [{ id: "g4", name: "科幻" }], genre_count: 1,
};
// 默认电影详情夹具包含可空字幕地址，供未上传字幕的用例使用。
export const movie: MovieDetail = {
  is_private: false,
  id: "movie-1", kind: "movie", name: "远方来信", synopsis: "一封信，穿越山海。", year: 2024,
  duration_seconds: 5400, poster_url: "/media/poster-1", video_url: "/media/video-1", subtitle_url: null,
  genres: [...movieCard.genres, { id: "g5", name: "家庭" }],
};
// 默认剧集详情夹具，各集没有字幕，供详情和播放器用例覆盖旧内容行为。
export const series: SeriesDetail = {
  is_private: false,
  id: "series-1", kind: "series", name: "群星之间", synopsis: "在遥远星系重逢。", year: 2025,
  poster_url: "/media/poster-2", genres: seriesCard.genres,
  seasons: [
    { id: "season-2", number: 2, episodes: [
      { id: "ep-3", number: 1, name: "归途", duration_seconds: 1800, video_url: "/media/ep-3", subtitle_url: null },
    ] },
    { id: "season-1", number: 1, episodes: [
      { id: "ep-2", number: 3, name: "灯塔", duration_seconds: 2400, video_url: "/media/ep-2", subtitle_url: null },
      { id: "ep-1", number: 1, name: "启程", duration_seconds: 2100, video_url: "/media/ep-1", subtitle_url: null },
      { id: "ep-4", number: 4, name: "静默航线", duration_seconds: null, video_url: null, subtitle_url: null },
    ] },
  ],
};
// 公开站测试响应允许使用的 JSON、目录或详情数据。
type PublicFixturePayload = JsonValue | CatalogFacets | CatalogPage | MovieDetail | SeriesDetail;

// 公开站测试中构造 JSON 响应。
export function json(value: PublicFixturePayload, status = 200) {
  return new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });
}
// 公开站测试中构造目录分页数据。
export function catalog(items: CatalogCard[], total = items.length, page = 1) {
  return json({ items, total, page, size: 25 });
}
// 只替换网络边界，测试仍执行共享客户端的请求编码和错误处理。
// 公开站测试中安装按 URL 分派的模拟服务。
export function serve(handler: (url: URL) => Response | Promise<Response>) {
  vi.stubGlobal("fetch", (input: string) => {
    const url = new URL(input, "http://localhost");
    if (url.pathname === "/api/viewer/session") return json({ error: "未登录" }, 401);
    // 未关注 facets 的旧页面用例默认返回合法空筛选项，避免把分页夹具误作 facets。
    if (url.pathname === "/api/catalog/facets") return json({ genres: [], years: [] });
    return handler(url);
  });
}
// 异步测试中创建可由测试控制完成时机的 Promise。
export function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}
