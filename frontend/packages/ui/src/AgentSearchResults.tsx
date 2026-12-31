import type { AgentSearchCard, AgentSearchResult } from "@movie-harbor/api-client";
import { detailPath, playbackPath, type PlaybackTarget } from "./contentPaths";
import { PosterFrame } from "./PosterFrame";

// 为站内详情和播放生成根路径，后台和公开站使用同一组链接。
function SearchCard({ card }: { card: AgentSearchCard }) {
  const { playback } = card;
  const movie = playback.kind === "movie";
  // 服务端已选定首个可播放单集，两条链接共用同一个目标。
  const target: PlaybackTarget = movie
    ? { kind: "movie", id: playback.movie_id }
    : { kind: "episode", seriesId: playback.series_id, id: playback.episode_id };
  const playLabel = movie ? "播放" : "从第一集播放";
  const metadata = [
    movie ? "电影" : "剧集",
    card.year,
    movie && card.duration_seconds !== null ? `${Math.ceil(card.duration_seconds / 60)} 分钟` : null,
    ...card.genres.map((genre) => genre.name),
    card.is_private ? "私密" : null,
  ].filter((value) => value !== null);
  return <div className="mh-agent-card">
    <PosterFrame title={card.name} posterUrl={card.poster_url} />
    <div className="mh-agent-card__copy">
      <h4>{card.name}</h4>
      <div className="mh-agent-card__meta">{metadata.join(" · ")}</div>
      {card.synopsis && <div className="mh-agent-card__synopsis">{card.synopsis}</div>}
      <div className="mh-agent-card__links">
        <a className="mh-button mh-button--compact" href={detailPath(target)} aria-label={`查看${card.name}详情`}>详情</a>
        <a className="mh-button mh-button--compact" href={playbackPath(target)} aria-label={`${playLabel}${card.name}`}>{playLabel}</a>
      </div>
    </div>
  </div>;
}

// 在当前搜索或个人历史中按原序显示结果；失效位置提供说明而无操作链接。
export function AgentSearchResults({ result, current = false }: { result: AgentSearchResult; current?: boolean }) {
  return <section className="mh-agent-results" aria-label={current ? "当前搜索结果" : "历史搜索结果"}>
    <h3>{result.summary}</h3>
    <div className="mh-agent-results__status">
      <span>第 {result.page} 批</span>
      {result.total !== undefined && <span>共 {result.total} 部</span>}
      {result.cards.length > 0 && !result.has_more && <span>已到最后一批</span>}
    </div>
    {result.cards.length === 0 ? <div>没有匹配影片。</div> : <ol>
      {result.cards.map((card, position) => <li key={position}>
        {card ? <SearchCard card={card} /> : <div className="mh-agent-card--unavailable">影片已不可用</div>}
      </li>)}
    </ol>}
  </section>;
}
