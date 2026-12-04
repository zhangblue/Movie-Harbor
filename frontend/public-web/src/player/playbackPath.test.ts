import { expect, it } from "vitest";
import { playbackPath } from "./playbackPath";

// 验证详情、选集和观看历史入口逐段编码标识，历史参数只在续播入口出现。
it("encodes movie and episode playback paths with optional history resume", () => {
  const movie = { kind: "movie", id: "电影/1" } as const;
  const episode = { kind: "episode", seriesId: "剧?1", id: "集#2%" } as const;
  expect(playbackPath(movie)).toBe("/movies/%E7%94%B5%E5%BD%B1%2F1/play");
  expect(playbackPath(movie, true)).toBe("/movies/%E7%94%B5%E5%BD%B1%2F1/play?resume=1");
  expect(playbackPath(episode)).toBe("/series/%E5%89%A7%3F1/play/%E9%9B%86%232%25");
  expect(playbackPath(episode, true)).toBe("/series/%E5%89%A7%3F1/play/%E9%9B%86%232%25?resume=1");
});
