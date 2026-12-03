import { ApiError, getViewerProgress, listViewerHistory, type ViewerHistoryItem, type ViewerHistoryPage } from "@movie-harbor/api-client";
import { useEffect, useRef, useState } from "react";
import { PosterFrame } from "@movie-harbor/ui";
import { useViewer } from "../auth/ViewerContext";
import { applyViewerProgressSnapshot, getProgress, readProgressSnapshot, toMergeRequest } from "../player/progressStore";

// 以当前查看设备的年月日生成分组键，避免 UTC 午夜改变本地日期归属。
function localDate(timestamp: string) {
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

  // 进入或刷新首页时先冲刷待同步进度，随后以服务端授权后的列表为准。
  useEffect(() => {
    if (!progressReady) return;
    let ignore = false;
    const load = async () => {
      try {
        if (page === 1) {
          const pending = toMergeRequest(readProgressSnapshot(viewerId));
          if (pending.progress.length || pending.cursors.length || pending.removals.length) await syncProgress();
        }
        if (ignore || !isCurrent()) return;
        const data = await listViewerHistory(page, viewerId);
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
  }, [attempt, expire, isCurrent, page, progressReady, syncProgress, validate, viewerId]);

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
            const id = encodeURIComponent(item.id);
            navigate(item.kind === "movie" ? `/movies/${id}/play?resume=1` : `/series/${encodeURIComponent(item.series_id)}/play/${id}?resume=1`);
            return;
          }
          if (!progress) {
            setResumeFailed(true);
            return;
          }
        }
      }
      // 规范快照已排除该条，重新从第一页读取以更新分组和总数。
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

  const groups = new Map<string, ViewerHistoryItem[]>();
  for (const item of result?.items ?? []) {
    const day = localDate(item.updated_at);
    const group = groups.get(day);
    if (group) group.push(item);
    else groups.set(day, [item]);
  }
  return <>
    {notice && <p role="status">{notice}</p>}
    {loading && <p role="status">正在加载观看历史…</p>}
    {listFailed && <p role="alert">观看历史加载失败。 <button className="pill" type="button" onClick={() => {
      setLoading(true); setListFailed(false); setAttempt((value) => value + 1);
    }}>重试</button></p>}
    {resumeFailed && <p role="alert">无法读取续播进度，请再次点击视频重试。</p>}
    {result && !loading && groups.size === 0 && <div className="empty-state">
      <p>暂无未播完的视频</p><a className="pill" href="/browse">浏览目录</a>
    </div>}
    {[...groups].map(([day, entries]) => <section className="history-day" key={day}>
      <h2><time dateTime={day}>{day}</time></h2>
      <ul className="catalog-grid catalog-grid--five">{entries.map((item) => {
        const percent = Math.min(99, Math.floor(item.position_seconds / item.duration_seconds * 100));
        const title = item.kind === "episode" ? item.series_name : item.name;
        const details = item.kind === "episode"
          ? `第 ${item.season_number} 季 · 第 ${item.episode_number} 集 · ${item.name}`
          : `电影 · ${item.year ?? "年份未知"}`;
        const progressLabel = percent < 1 ? "已观看不到 1%" : `已观看 ${percent}%`;
        return <li key={`${item.kind}:${item.id}`}>
          <button className="mh-poster-card history-entry" type="button"
            aria-label={`继续观看 ${title} · ${details} · ${progressLabel}`}
            disabled={opening || loading} onClick={() => { void resume(item); }}>
            <PosterFrame title={title} posterUrl={item.poster_url}>
              <span className="history-progress" aria-hidden="true">{percent < 1 ? "<1%" : `${percent}%`}</span>
            </PosterFrame>
            <span className="mh-poster-card__copy history-entry__copy">
              <strong className="mh-poster-card__title">{title}</strong>
              <span className="mh-poster-card__meta">{details}</span>
            </span>
          </button>
        </li>;
      })}</ul>
    </section>)}
    {result && result.page * result.size < result.total && !listFailed && <button className="pill" type="button" disabled={loading || opening} onClick={() => {
      setLoading(true); setPage(result.page + 1);
    }}>加载更多</button>}
  </>;
}
