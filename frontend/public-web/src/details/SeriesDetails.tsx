import { seasonDisplayName } from "@movie-harbor/ui";
import { useCallback, useState } from "react";
import { getSeriesDetail } from "@movie-harbor/api-client";
import { Loading, RequestError } from "../app/RequestState";
import { usePublicRequest } from "../app/usePublicRequest";
import { DetailsLayout, durationLabel } from "./DetailsLayout";
import { playbackPath } from "../player/playbackPath";
import { orderEpisodes, orderSeasons } from "../series/ordering";

// 由应用路由渲染剧集详情和按季排列的单集。
export function SeriesDetails({ id }: { id: string }) {
  // 内容标识变化时重新读取剧集详情，再按返回的季和集展示。
  const load = useCallback(() => getSeriesDetail(id), [id]);
  const { state, retry } = usePublicRequest(load);
  const [selectedSeason, setSelectedSeason] = useState<string>();
  if (state.status === "loading") return <Loading />;
  if (state.status === "error") return <RequestError error={state.error} retry={retry} />;
  // 公开接口已按发布状态和权限筛选内容；这里只展示返回的单集，不推测或补造缺失集数。
  const seasons = orderSeasons(state.data.seasons);
  const season = seasons.find((item) => item.id === selectedSeason) ?? seasons[0];
  const episodes = orderEpisodes(season?.episodes ?? []);
  return <>
    <DetailsLayout detail={state.data}><p>{seasons.length} 季</p></DetailsLayout>
    <section className="series-episodes" aria-labelledby="episodes-title">
      <h2 id="episodes-title">剧集选集</h2>
      <div className="season-switch" role="group" aria-label="选择季">
        {seasons.map((item) => <button type="button" className={`pill${season?.id === item.id ? " is-active" : ""}`}
          aria-pressed={season?.id === item.id} key={item.id} onClick={() => setSelectedSeason(item.id)}>{seasonDisplayName(item.number, item.name)}</button>)}
      </div>
      {season && <h3>{seasonDisplayName(season.number, season.name)}</h3>}
      {episodes.length ? <ol className="episode-list" aria-label={`${seasonDisplayName(season.number, season.name)}单集`}>
        {episodes.map((episode) => {
          const label = `第 ${episode.number} 集 · ${episode.name}`;
          const duration = durationLabel(episode.duration_seconds);
          return <li key={episode.id}>
            {episode.video_url ? <a className="episode-card" aria-label={`${label}，${duration}`}
              href={playbackPath({ kind: "episode", seriesId: id, id: episode.id })}>
              <span className="episode-name">{label}</span><span className="episode-duration">{duration}</span>
            </a> : <div className="episode-card is-unavailable">
              <span className="episode-name">{label}（暂无可播放视频）</span><span className="episode-duration">{duration}</span>
            </div>}
          </li>;
        })}
      </ol> : <p className="empty-state">暂无公开单集。</p>}
    </section>
  </>;
}
