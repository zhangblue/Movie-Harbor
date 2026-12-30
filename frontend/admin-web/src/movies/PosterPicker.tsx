import { useEffect, useRef, useState } from "react";
import type { MediaSummary } from "@movie-harbor/api-client";

// 每个海报地址独立记录加载失败，首帧错误和缺图都显示同一占位。
function PosterPreview({ source, readOnly }: { source?: string; readOnly: boolean }) {
  const [failed, setFailed] = useState(false);
  if (!source || failed) return <div className="poster-blank" aria-hidden="true" />;
  return <>
    <img src={source} alt="当前海报预览" onError={() => setFailed(true)} />
    {!readOnly && <span className="movie-poster-change">点击替换海报</span>}
  </>;
}

// 展示当前海报或待替换预览，供内容编辑时选择文件。
export function PosterPicker({ current, file, onSelect, readOnly, disabled }: {
  current: MediaSummary | null; file: File | null; onSelect: (file: File) => void; readOnly: boolean; disabled: boolean;
}) {
  const input = useRef<HTMLInputElement>(null);
  const [preview, setPreview] = useState<string | null>(null);
  // 文件变化时创建预览地址；更换文件、转只读或卸载时释放地址，避免占用资源。
  useEffect(() => {
    if (!file || readOnly) { setPreview(null); return; }
    const url = URL.createObjectURL(file);
    setPreview(url);
    return () => URL.revokeObjectURL(url);
  }, [file, readOnly]);
  const source = readOnly ? current?.url : preview ?? current?.url;
  // 地址变化时仅重建预览，避免挂载后的重置副作用覆盖刚收到的加载错误。
  const picture = <PosterPreview key={source} source={source} readOnly={readOnly} />;
  return <div className="movie-poster">
    {readOnly ? <div className="movie-poster-frame">{picture}</div> : <>
      <button className="movie-poster-frame" type="button" aria-label="选择或替换海报" disabled={disabled} onClick={() => input.current?.click()}>{picture}</button>
      <input ref={input} aria-label="海报文件" type="file" accept="image/jpeg,image/png,image/webp" hidden disabled={disabled} onChange={(event) => {
        const selected = event.currentTarget.files?.[0];
        if (selected) onSelect(selected);
        event.currentTarget.value = "";
      }} />
      <p>建议比例 2:3，支持 JPG、PNG、WebP</p>
      {file && <p>待上传：{file.name}</p>}
    </>}
    {current && <p><a href={current.url} target="_blank" rel="noreferrer">已保存海报：{current.original_name}</a></p>}
  </div>;
}
