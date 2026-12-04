import { ApiError, type MediaSummary } from "@movie-harbor/api-client";
import { Button, Field } from "@movie-harbor/ui";
import { classifyEditorWriteError } from "../content/editorSupport";
import { MediaDownloadLink } from "./MediaDownloadLink";

// 字幕选择器展示已保存的媒体、本地文件选择及错误，由编辑器提供写入回调。
interface SubtitlePickerProps {
  current: MediaSummary | null;
  file: File | null;
  readOnly: boolean;
  disabled: boolean;
  error: string;
  selectionError: string;
  onSelect: (file: File | null) => void;
  onRemove: () => void;
}

// 选择文件后检查 WebVTT、SSA 和 ASS 的扩展名及大小；错误会阻止发布，编码和内容继续由服务端验证。
export function subtitleSelectionError(file: File | null): string {
  if (!file) return "";
  const extension = file.name.slice(file.name.lastIndexOf(".")).toLowerCase();
  if (![".vtt", ".ssa", ".ass"].includes(extension) || file.size === 0) {
    return "请选择非空的 UTF-8 WebVTT（.vtt）、SSA（.ssa）或 ASS（.ass）字幕文件。";
  }
  if (file.size > 5 * 1024 * 1024) return "字幕文件不能超过 5 MiB。";
  return "";
}

// 在保存失败时生成字幕区的中文反馈，会话和版本冲突继续交给编辑器处理。
export function subtitleUploadMessage(error: Error, videoSaved: boolean): string | null {
  if (error instanceof ApiError && [401, 403, 409].includes(error.status)) return null;
  const prefix = videoSaved ? "视频已保存，字幕可单独重试。" : "";
  if (error instanceof ApiError && error.status === 413) return `${prefix}字幕文件不能超过 5 MiB。`;
  if (error instanceof ApiError && [400, 415, 422].includes(error.status)) {
    return `${prefix}字幕保存失败，请选择有效的 UTF-8 WebVTT（.vtt）、SSA（.ssa）或 ASS（.ass）文件。`;
  }
  const reason = classifyEditorWriteError(error);
  return reason.kind === "message" ? `${prefix}字幕保存失败。${reason.message}` : null;
}

// 在视频下方展示字幕保存和选择状态，允许显式取消无法使用的文件。
export function SubtitlePicker({ current, file, readOnly, disabled, error, selectionError, onSelect, onRemove }: SubtitlePickerProps) {
  const message = selectionError || error;

  return <div className="movie-field-wide editor-subtitle">
    {readOnly && <p><strong>字幕文件</strong></p>}
    {current
      ? <p className="editor-media-row"><span>已保存字幕：{current.original_name}</span><MediaDownloadLink url={current.url} kind="subtitle" /></p>
      : <p>尚未上传字幕</p>}
    {!readOnly && <>
      <Field label="字幕文件" helpText="可选，支持 UTF-8 WebVTT（.vtt）、SSA（.ssa）或 ASS（.ass），最大 5 MiB。可以单独补传。" error={message && <span role="alert">{message}</span>}>
        <input type="file" accept=".vtt,text/vtt,.ssa,text/x-ssa,.ass,text/x-ass" disabled={disabled} onChange={(event) => {
          const selected = event.currentTarget.files?.[0];
          event.currentTarget.value = "";
          // 关闭文件选择窗口会保留当前选择，由编辑器根据校验结果决定是否上传和发布。
          if (selected) onSelect(selected);
        }} />
      </Field>
      {file
        ? <p className="editor-media-row"><span>{selectionError ? `无法使用：${file.name}` : `待上传：${file.name}（${file.size} 字节）`}</span><Button compact disabled={disabled} onClick={() => onSelect(null)}>取消选择</Button></p>
        : current && <Button compact disabled={disabled} onClick={onRemove}>移除字幕</Button>}
    </>}
  </div>;
}
