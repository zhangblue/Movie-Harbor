import { Field } from "@movie-harbor/ui";
import type { ApiUploadProgress, MediaSummary } from "@movie-harbor/api-client";
import { MediaDownloadLink } from "./MediaDownloadLink";

// 展示当前视频的预览与下载、待上传文件和进度，供电影和单集编辑区使用。
export function VideoPicker({ current, file, onSelect, readOnly, disabled, progress }: {
  current: MediaSummary | null; file: File | null; onSelect: (file: File) => void; readOnly: boolean; disabled: boolean; progress: ApiUploadProgress | null;
}) {
  return <div className="movie-field-wide">
    {current ? <><p className="editor-media-row"><a href={current.url} target="_blank" rel="noreferrer">已保存视频：{current.original_name}</a><MediaDownloadLink url={current.url} kind="video" /></p><p className="media-local-path"><span>本地存储路径：</span><code>{current.local_path}</code></p></> : <p>尚未上传视频</p>}
    {!readOnly && <><Field label="视频文件" helpText="仅支持浏览器可直接播放的视频，不自动转码。"><input type="file" accept="video/mp4,video/webm" disabled={disabled} onChange={(event) => {
      const selected = event.currentTarget.files?.[0];
      if (selected) onSelect(selected);
      event.currentTarget.value = "";
    }} /></Field>{file && <><p>待上传：{file.name}（{file.size} 字节）</p><div className="video-upload-progress-slot">
      {progress && <div className="video-upload-progress" aria-live="polite">
        <div className="video-upload-progress__label">
          <span>{progress.phase === "processing" ? "上传完成，正在校验并保存…" : "正在上传视频…"}</span>
          {progress.phase === "uploading" && progress.percent !== null && <strong>{progress.percent}%</strong>}
        </div>
        <progress
          aria-label="视频上传进度"
          max={100}
          value={progress.phase === "processing" ? 100 : progress.percent ?? undefined}
        />
      </div>}
    </div></>}</>}
  </div>;
}
