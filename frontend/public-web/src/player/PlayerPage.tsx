import { seasonDisplayName } from "@movie-harbor/ui";
import { useViewer } from "../auth/ViewerContext";
import { useCallback, useEffect } from "react";
import { getMovieDetail, getSeriesDetail, type SeriesDetail } from "@movie-harbor/api-client";
import { Loading, NotFound, RequestError } from "../app/RequestState";
import { PageHeading } from "../app/PageHeading";
import { usePublicRequest } from "../app/usePublicRequest";
import { orderedPlayableEpisodes, type OrderedEpisode } from "../series/ordering";
import { EpisodePicker } from "./EpisodePicker";
import { playbackPath } from "./playbackPath";
import { getRecentEpisode, setRecentEpisode } from "./progressStore";
import { VideoPlayer } from "./VideoPlayer";

// 公开站路由导航回调，支持替换当前浏览器历史记录。
type Navigate = (href: string, replace?: boolean) => void;

// 由电影播放路由渲染，加载详情并在存在视频时提供播放器及可选字幕。
export function MoviePlayerPage({ id, resume }: { id: string; resume?: boolean }) {
  const { viewerId, progressReady } = useViewer();
  // 播放路由变化时读取电影视频地址，失败时交给请求状态界面处理。
  const load = useCallback(() => getMovieDetail(id), [id]);
  const { state, retry } = usePublicRequest(load);
  if (viewerId && !progressReady) return <Loading />;
  if (state.status === "loading") return <Loading />;
  if (state.status === "error") return <RequestError error={state.error} retry={retry} />;
  if (!state.data.video_url) return <NotFound />;
  return <section className="player-page">
    <PageHeading title={state.data.name} backHref={`/movies/${encodeURIComponent(id)}`} backLabel="返回电影详情" />
    <div className="player-layout">
      <div>
        <VideoPlayer key={viewerId ?? "anonymous"} viewerId={viewerId} resume={resume} contentKey={`movie:${id}`} src={state.data.video_url} subtitleUrl={state.data.subtitle_url} title={`播放 ${state.data.name}`} />
      </div>
    </div>
  </section>;
}

// 由剧集播放路由渲染，加载详情后交给选集播放器。
export function SeriesPlayerPage({ id, episodeId, navigate, resume }: {
  id: string;
  episodeId?: string;
  navigate: Navigate;
  resume?: boolean;
}) {
  const { viewerId, progressReady } = useViewer();
  // 播放路由变化时读取剧集和单集，供后续选择有效播放目标。
  const load = useCallback(() => getSeriesDetail(id), [id]);
  const { state, retry } = usePublicRequest(load);
  if (viewerId && !progressReady) return <Loading />;
  if (state.status === "loading") return <Loading />;
  if (state.status === "error") return <RequestError error={state.error} retry={retry} />;
  return <LoadedSeriesPlayer detail={state.data} episodeId={episodeId} navigate={navigate} resume={resume} />;
}

// 由剧集播放页渲染已加载内容，并协调选集、最近观看和导航。
function LoadedSeriesPlayer({ detail, episodeId, navigate, resume }: {
  detail: SeriesDetail;
  episodeId?: string;
  navigate: Navigate;
  resume?: boolean;
}) {
  const { viewerId, syncProgress } = useViewer();
  const episodes = orderedPlayableEpisodes(detail.seasons);
  const recentId = getRecentEpisode(`series:${detail.id}`, undefined, viewerId);
  const selected = episodeId
    ? episodes.find((episode) => episode.id === episodeId)
    : episodes.find((episode) => episode.id === recentId) ?? episodes[0];

  useEffect(() => {
    // 未指定单集时替换为最近观看或首集地址，便于刷新和分享当前播放位置。
    if (!episodeId && selected) navigate(playbackPath({ kind: "episode", seriesId: detail.id, id: selected.id }), true);
  }, [detail.id, episodeId, navigate, selected?.id]);
  useEffect(() => {
    // 选集确定后记录最近观看，下一次进入剧集时可恢复该单集。
    if (selected) {
      setRecentEpisode(`series:${detail.id}`, selected.id, undefined, viewerId);
      if (viewerId) void syncProgress();
    }
  }, [detail.id, selected?.id, viewerId, syncProgress]);

  if (!selected?.video_url) return <NotFound />;
  const currentIndex = episodes.findIndex((episode) => episode.id === selected.id);
  const previous = currentIndex > 0 ? episodes[currentIndex - 1] : undefined;
  const next = currentIndex < episodes.length - 1 ? episodes[currentIndex + 1] : undefined;
  // 在剧集播放器渲染前后集按钮时生成可读标签。
  const navigationLabel = (direction: "上一集" | "下一集", episode?: OrderedEpisode) =>
    episode ? `${direction}：第 ${episode.number} 集 · ${episode.name}` : direction;
  // 选择单集时先保存最近观看记录，再导航到对应播放地址。
  const choose = (episode: OrderedEpisode) => {
    setRecentEpisode(`series:${detail.id}`, episode.id, undefined, viewerId);
    if (viewerId) void syncProgress();
    navigate(playbackPath({ kind: "episode", seriesId: detail.id, id: episode.id }));
  };
  return <section className="player-page">
    <PageHeading title={`第 ${selected.number} 集 · ${selected.name}`} eyebrow={`${detail.name} · ${seasonDisplayName(selected.seasonNumber, detail.seasons.find((season) => season.id === selected.seasonId)?.name)}`}
      backHref={`/series/${encodeURIComponent(detail.id)}`} backLabel="返回剧集详情" />
    <div className="player-layout">
      <div>
        {/* 以单集身份重建播放器，浏览器随视频一起释放上一集的字幕轨。 */}
        <VideoPlayer key={`${viewerId ?? "anonymous"}:${selected.id}`} viewerId={viewerId} seriesId={detail.id} resume={resume} contentKey={`episode:${selected.id}`} src={selected.video_url} subtitleUrl={selected.subtitle_url}
          onComplete={() => {
            // 完成当前集后只推进下次进入时的游标，不主动播放或改变当前路由。
            if (next) {
              setRecentEpisode(`series:${detail.id}`, next.id, undefined, viewerId);
              if (viewerId) void syncProgress();
            }
          }}
          title={`播放 ${detail.name} 第 ${selected.number} 集 ${selected.name}`} />
        <div className="episode-navigation">
          <button type="button" className="pill" disabled={!previous} onClick={() => { if (previous) choose(previous); }}>{navigationLabel("上一集", previous)}</button>
          <button type="button" className="pill" disabled={!next} onClick={() => { if (next) choose(next); }}>{navigationLabel("下一集", next)}</button>
        </div>
      </div>
      {/* 选集板块使用剧集详情的名称，切季或切集时继续标识当前剧集。 */}
      <EpisodePicker key={selected.id} seriesName={detail.name} seasons={detail.seasons} current={selected} select={choose} />
    </div>
  </section>;
}
