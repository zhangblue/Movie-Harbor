import { useState, type ReactNode } from "react";
import type { MovieDetail, SeriesDetail } from "@movie-harbor/api-client";
import { PageHeading } from "../app/PageHeading";
import { Credits, DoubanRating } from "./ScreenInfo";

// 在单集列表渲染时将时长转换为展示文字。
export function durationLabel(seconds: number | null) {
  return seconds === null ? "时长未知" : `${Math.ceil(seconds / 60)} 分钟`;
}

// 由电影和剧集详情页渲染共享的内容信息布局。
export function DetailsLayout({ detail, children }: { detail: MovieDetail | SeriesDetail; children: ReactNode }) {
  const [posterFailed, setPosterFailed] = useState(false);
  return <>
    <PageHeading title={detail.name} eyebrow={detail.kind === "movie" ? "MOVIE" : "SERIES"} backHref="/" backLabel="返回首页" />
    <article className="detail-layout">
      <div className="detail-poster">
        {detail.poster_url && !posterFailed ? <img src={detail.poster_url} alt={`${detail.name}海报`} onError={() => setPosterFailed(true)} />
          : <div className="poster-blank" aria-hidden="true" />}
      </div>
      <div className="detail-copy">
        {detail.is_private && <span className="privacy-badge">私密</span>}
        <p className="detail-meta">{detail.kind === "movie" ? "电影" : "剧集"} · {detail.year ?? "年份未知"}
          {detail.kind === "movie" ? ` · ${durationLabel(detail.duration_seconds)}` : ""}
          <DoubanRating info={detail.screen_info} />
        </p>
        <div className="detail-genres" aria-label="全部题材">{detail.genres.map((genre) => <span className="mh-genre" key={genre.id}>{genre.name}</span>)}</div>
        <p className="synopsis">{detail.synopsis || "暂无简介。"}</p>
        <Credits info={detail.screen_info} />
        {children}
      </div>
    </article>
  </>;
}
