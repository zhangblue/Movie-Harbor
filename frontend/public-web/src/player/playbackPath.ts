// 区分电影和指定剧集单集所需的播放路由标识。
type PlaybackTarget = { kind: "movie"; id: string } | { kind: "episode"; seriesId: string; id: string };

// 在详情、选集和观看历史导航时逐段编码标识，按需传递恢复观看位置的参数。
export function playbackPath(target: PlaybackTarget, resume = false) {
  const id = encodeURIComponent(target.id);
  const path = target.kind === "movie"
    ? `/movies/${id}/play`
    : `/series/${encodeURIComponent(target.seriesId)}/play/${id}`;
  return resume ? `${path}?resume=1` : path;
}
