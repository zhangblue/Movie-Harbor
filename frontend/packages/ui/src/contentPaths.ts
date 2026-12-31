// 区分电影和指定剧集单集所需的播放路由标识。
export type PlaybackTarget = { kind: "movie"; id: string } | { kind: "episode"; seriesId: string; id: string };

// 目录、助手和播放器共用公开站详情地址，单集返回所属整剧。
export function detailPath(target: PlaybackTarget | { kind: "series"; id: string }) {
  if (target.kind === "movie") return `/movies/${encodeURIComponent(target.id)}`;
  const seriesId = target.kind === "episode" ? target.seriesId : target.id;
  return `/series/${encodeURIComponent(seriesId)}`;
}

// 从详情路径生成播放链接，单集标识独立编码，观看历史按需开启续播。
export function playbackPath(target: PlaybackTarget, resume = false) {
  const base = `${detailPath(target)}/play`;
  const path = target.kind === "episode" ? `${base}/${encodeURIComponent(target.id)}` : base;
  return resume ? `${path}?resume=1` : path;
}
