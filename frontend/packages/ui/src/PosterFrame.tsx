import { useEffect, useState, type ReactNode } from "react";

// 海报区域接收影片名称、媒体地址和可选叠加内容。
export interface PosterFrameProps {
  title: string;
  posterUrl?: string | null;
  children?: ReactNode;
}

// 首页和历史卡片都用此组件渲染同一比例的海报，缺图或加载失败时显示纯色占位。
export function PosterFrame({ title, posterUrl, children }: PosterFrameProps) {
  const [posterFailed, setPosterFailed] = useState(false);
  // 海报地址更换后允许重新加载，旧图片的失败状态不沿用到新地址。
  useEffect(() => setPosterFailed(false), [posterUrl]);
  const displayedPoster = posterUrl && !posterFailed ? posterUrl : null;
  return <span className={`mh-poster-card__frame${displayedPoster ? "" : " is-blank"}`}>
    {displayedPoster
      ? <img src={displayedPoster} alt={`${title}海报`} loading="lazy" onError={() => setPosterFailed(true)} />
      : <span className="poster-blank" aria-hidden="true" />}
    {children}
  </span>;
}
