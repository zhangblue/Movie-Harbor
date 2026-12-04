import { ApiError, getViewerProgress, listViewerHistory, type ViewerHistoryItem, type ViewerHistoryPage } from "@movie-harbor/api-client";
import { useEffect, useRef, useState } from "react";
import { PosterFrame, seasonDisplayName } from "@movie-harbor/ui";
import { PosterPrivacyBadge } from "../app/PosterPrivacyBadge";
import { useViewer } from "../auth/ViewerContext";
import { playbackPath } from "../player/playbackPath";
import { applyViewerProgressSnapshot, countPendingProgressOperations, getProgress, readProgressSnapshot, toMergeRequest } from "../player/progressStore";

// 按当前设备时区格式化海报上的日期；排序仍使用完整的保存时间。
function formatWatchDate(timestamp: string) {
  const date = new Date(timestamp);
  return [date.getFullYear(), date.getMonth() + 1, date.getDate()]
    .map((part) => String(part).padStart(2, "0")).join("-");
}

// 合并分页条目，进度变化导致跨页重复时保留该视频更新的一条。
function mergeEntries(current: ViewerHistoryItem[], incoming: ViewerHistoryItem[]) {
  const records = new Map(current.map((item) => [`${item.kind}:${item.id}`, item]));
  for (const item of incoming) {
    const key = `${item.kind}:${item.id}`;
    const previous = records.get(key);
    if (!previous || Date.parse(item.updated_at) >= Date.parse(previous.updated_at)) records.set(key, item);
  }
  return [...records.values()].sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at));
}

// 为已认证账号渲染历史页，身份改变或离开页面后丢弃异步结果。
export function HistoryPage({ viewerId, isCurrent, navigate }: {
  viewerId: string; isCurrent: () => boolean; navigate: (href: string) => void;
}) {
  const { expire, progressReady, syncProgress, validate } = useViewer();
  const alive = useRef(false);
  const [page, setPage] = useState(1);
  const [search, setSearch] = useState("");
  const query = search.trim();
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<ViewerHistoryPage>();
  const [loading, setLoading] = useState(true);
  const [opening, setOpening] = useState(false);
  const [listFailed, setListFailed] = useState(false);
  const [resumeFailed, setResumeFailed] = useState(false);
  const [notice, setNotice] = useState("");

  // 组件卸载后停止续播异步收尾，避免返回其他页面时突然跳回播放器。
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  // 读取第一页前尝试同步待上传进度，随后读取当前关键词的授权列表。
  useEffect(() => {
    if (!progressReady) return;
    let ignore = false;
    const load = async () => {
      try {
        if (page === 1) {
          const pending = toMergeRequest(readProgressSnapshot(viewerId));
          if (countPendingProgressOperations(pending) > 0) await syncProgress();
        }
        if (ignore || !isCurrent()) return;
        const data = await listViewerHistory(page, viewerId, query);
        if (ignore || !isCurrent()) return;
        setResult((previous) => ({ ...data, items: mergeEntries(page === 1 ? [] : previous?.items ?? [], data.items) }));
      } catch (error) {
        if (ignore || !isCurrent()) return;
        if (error instanceof ApiError && error.status === 401) expire();
        else {
          setListFailed(true);
          if (error instanceof ApiError && error.status === 409) void validate();
        }
      } finally {
        if (!ignore && isCurrent()) setLoading(false);
      }
    };
    void load();
    return () => { ignore = true; };
  }, [attempt, expire, isCurrent, page, progressReady, query, syncProgress, validate, viewerId]);

  // 片名改变时从第一页查全量历史，丢弃上一关键词的分页结果和提示。
  function updateSearch(value: string) {
    setSearch(value);
    if (value.trim() === query) return;
    setPage(1);
    setResult(undefined);
    setLoading(true);
    setListFailed(false);
    setResumeFailed(false);
    setNotice("");
  }

  // 历史条目可能已在其他设备完成或移除，重新读取规范进度后再进入播放器。
  async function resume(item: ViewerHistoryItem) {
    setOpening(true);
    setResumeFailed(false);
    setNotice("");
    // 同一设备离开页面或切换身份时，禁止写回缓存及导航。
    const active = () => alive.current && isCurrent();
    try {
      const snapshot = await getViewerProgress(viewerId);
      if (!active()) return;
      const record = snapshot.progress.find((value) => value.kind === item.kind && value.id === item.id);
      const key = `${item.kind}:${item.id}` as const;
      if (record && !record.completed && record.position_seconds > 0) {
        const local = readProgressSnapshot(viewerId);
        const newer = local.progress[key]?.updatedAt ?? -Infinity;
        const removed = Math.max(local.removals[key] ?? -Infinity,
          item.kind === "episode" ? local.removals[`series:${item.series_id}`] ?? -Infinity : -Infinity);
        if (removed < Math.max(newer, Date.parse(record.updated_at))) {
          // 仅合并选中的记录，保留比服务端快照更新的本地播放位置。
          applyViewerProgressSnapshot({ progress: [record], cursors: [], results: [] }, viewerId);
          const progress = getProgress(key, undefined, viewerId);
          if (progress && !progress.completed && progress.position > 0) {
            // 规范进度确认可续播后，跳转到具体视频并传递恢复位置的参数。
            navigate(playbackPath(item.kind === "movie" ? item : { kind: "episode", seriesId: item.series_id, id: item.id }, true));
            return;
          }
          if (!progress) {
            setResumeFailed(true);
            return;
          }
        }
      }
      // 规范快照已排除该条，重新从第一页读取以更新列表和总数。
      setNotice("观看记录已更新");
      setListFailed(false);
      setLoading(true);
      setPage(1);
      setAttempt((value) => value + 1);
    } catch (error) {
      if (!active()) return;
      if (error instanceof ApiError && error.status === 401) expire();
      else {
        setResumeFailed(true);
        if (error instanceof ApiError && error.status === 409) void validate();
      }
    } finally {
      if (active()) setOpening(false);
    }
  }

  const entries = result?.items ?? [];
  return <>
    <div className="history-search" role="search" aria-label="查询观看历史">
      <label className="browse-field">
        <span>影片名称</span>
        <input type="search" placeholder="输入电影或剧集名称" value={search} disabled={opening}
          onChange={(event) => updateSearch(event.target.value)} />
      </label>
      {query && <button className="pill" type="button" disabled={opening} onClick={() => updateSearch("")}>清除查询</button>}
    </div>
    {notice && <p role="status">{notice}</p>}
    {loading && <p role="status">正在加载观看历史…</p>}
    {listFailed && <p role="alert">观看历史加载失败。 <button className="pill" type="button" onClick={() => {
      setLoading(true); setListFailed(false); setAttempt((value) => value + 1);
    }}>重试</button></p>}
    {resumeFailed && <p role="alert">无法读取续播进度，请再次点击视频重试。</p>}
    {result && !loading && entries.length === 0 && <div className="empty-state">
      {query ? <p>没有找到匹配的观看记录</p> : <>
        <p>暂无未播完的视频</p><a className="pill" href="/browse">浏览目录</a>
      </>}
    </div>}
    {entries.length > 0 && <ul className="catalog-grid catalog-grid--five" aria-label="未播完的影片">
      {entries.map((item) => {
        const percent = Math.min(99, Math.floor(item.position_seconds / item.duration_seconds * 100));
        const title = item.kind === "episode" ? item.series_name : item.name;
        const details = item.kind === "episode"
          ? `${seasonDisplayName(item.season_number, item.season_name)} · 第 ${item.episode_number} 集 · ${item.name}`
          : `电影 · ${item.year ?? "年份未知"}`;
        const progressLabel = percent < 1 ? "已观看不到 1%" : `已观看 ${percent}%`;
        const watchDate = formatWatchDate(item.updated_at);
        return <li key={`${item.kind}:${item.id}`}>
          <button className="mh-poster-card history-entry" type="button"
            aria-label={`继续观看 ${title} · ${details}${item.is_private ? " · 私密" : ""} · 最后观看 ${watchDate} · ${progressLabel}`}
            disabled={opening || loading} onClick={() => { void resume(item); }}>
            <PosterFrame title={title} posterUrl={item.poster_url}>
              {item.is_private && <PosterPrivacyBadge />}
              <span className="history-poster-footer" aria-hidden="true">
                <time className="history-date" dateTime={item.updated_at}>{watchDate}</time>
                <span className="history-progress">已观看 {percent < 1 ? "<1%" : `${percent}%`}</span>
              </span>
            </PosterFrame>
            <span className="mh-poster-card__copy history-entry__copy">
              <strong className="mh-poster-card__title">{title}</strong>
              <span className="mh-poster-card__meta">{details}</span>
            </span>
          </button>
        </li>;
      })}
    </ul>}
    {result && result.page * result.size < result.total && !listFailed && <button className="pill" type="button" disabled={loading || opening} onClick={() => {
      setLoading(true); setPage(result.page + 1);
    }}>加载更多</button>}
  </>;
}
