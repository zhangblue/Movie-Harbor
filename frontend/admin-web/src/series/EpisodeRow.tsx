import { useEffect, useState } from "react";
import type { ApiUploadProgress, EpisodeResponse } from "@movie-harbor/api-client";
import { Button, Field } from "@movie-harbor/ui";
import { useMounted } from "../app/useMounted";
import { SubtitlePicker, subtitleSelectionError } from "../movies/SubtitlePicker";
import { VideoPicker } from "../movies/VideoPicker";
import { canAct, statusNames } from "./permissions";

// 定义单集可编辑字段，在单集表单与保存回调间传递。
export type EpisodeFields = { number: number; name: string; duration_seconds: number | null };
// 单集表单提交时传递两个独立的待上传文件及各自的反馈回调。
export type EpisodeMedia = {
  video: File | null;
  subtitle: File | null;
  onVideoUploaded: () => void;
  onVideoProgress: (progress: ApiUploadProgress) => void;
  onSubtitleUploaded: () => void;
  onSubtitleError: (message: string) => void;
};
// 定义单集保存、转换和删除回调，在季卡片与单集行间传递。
export type EpisodeActions = {
  save: (
    episode: EpisodeResponse,
    fields: EpisodeFields,
    media: EpisodeMedia,
    publish: boolean,
  ) => Promise<boolean>;
  transition: (episode: EpisodeResponse, action: "publish" | "archive" | "draft") => void;
  remove: (episode: EpisodeResponse) => void;
  removeSubtitle: (episode: EpisodeResponse) => void;
};
// 展示单集表单、视频、字幕和生命周期操作，在展开季时使用。
export function EpisodeRow({ episode, disabled, actions }: { episode: EpisodeResponse; disabled: boolean; actions: EpisodeActions }) {
  const [name, setName] = useState(episode.name);
  const [number, setNumber] = useState(String(episode.number));
  const [minutes, setMinutes] = useState(episode.duration_seconds === null ? "" : String(episode.duration_seconds / 60));
  const [file, setFile] = useState<File | null>(null);
  const [uploadProgress, setUploadProgress] = useState<ApiUploadProgress | null>(null);
  const [subtitle, setSubtitle] = useState<File | null>(null);
  const [subtitleError, setSubtitleError] = useState("");
  const mounted = useMounted();
  // 单集身份和服务端文本变化时同步字段，媒体写入更新版本时保留尚未提交的文本。
  useEffect(() => {
    setName(episode.name); setNumber(String(episode.number));
    setMinutes(episode.duration_seconds === null ? "" : String(episode.duration_seconds / 60));
  }, [episode.id, episode.name, episode.number, episode.duration_seconds, episode.status]);
  // 退出草稿时清除待上传媒体和相关反馈，归档或发布界面只显示已保存资产。
  useEffect(() => {
    if (episode.status !== "draft") {
      setFile(null); setUploadProgress(null); setSubtitle(null); setSubtitleError("");
    }
  }, [episode.status]);
  const readOnly = !canAct(episode, "edit");
  const selectionError = subtitleSelectionError(subtitle);
  return <form className="series-episode" aria-label={`第 ${episode.number} 集 · ${episode.name}`} onSubmit={(event) => {
    event.preventDefault();
    const publish = (event.nativeEvent as SubmitEvent).submitter?.getAttribute("value") === "publish";
    // 提交时再次检查发布资格，无效字幕可留待处理，其他草稿字段和视频仍可保存。
    if (!name.trim() || readOnly || (publish && selectionError)) return;
    setSubtitleError("");
    // 每个成功关联的文件单独清除；字幕步骤失败时视频仍显示为已保存。
    void actions.save(
      episode,
      { number: Number(number), name, duration_seconds: minutes === "" ? null : Math.round(Number(minutes) * 60) },
      {
        video: file,
        subtitle: selectionError ? null : subtitle,
        onVideoUploaded: () => { if (mounted.current) setFile(null); },
        onVideoProgress: (progress) => { if (mounted.current) setUploadProgress(progress); },
        onSubtitleUploaded: () => { if (mounted.current) setSubtitle(null); },
        onSubtitleError: (message) => { if (mounted.current) setSubtitleError(message); },
      },
      publish,
    ).finally(() => { if (mounted.current) setUploadProgress(null); });
  }}>
    <p>第 {episode.number} 集 · {episode.name} <span>{statusNames[episode.status] ?? "未知状态"}</span></p>
    <div className="movie-inline-fields">
      <Field label="集序号" className="movie-field-short"><input type="number" min="1" required disabled={disabled || readOnly} value={number} onChange={(e) => setNumber(e.target.value)} /></Field>
      <Field label="单集名称" className="movie-field-medium"><input required disabled={disabled || readOnly} value={name} onChange={(e) => setName(e.target.value)} /></Field>
      <Field label="时长（分钟）" className="movie-field-short"><input type="number" min="0" step="any" disabled={disabled || readOnly} value={minutes} onChange={(e) => setMinutes(e.target.value)} /></Field>
    </div>
    <VideoPicker current={episode.video} file={file} onSelect={setFile} readOnly={readOnly} disabled={disabled} progress={uploadProgress} />
    <SubtitlePicker current={episode.subtitle ?? null} file={subtitle} readOnly={readOnly} disabled={disabled} error={subtitleError} selectionError={selectionError}
      onSelect={(selected) => { setSubtitle(selected); setSubtitleError(""); }}
      onRemove={() => { setSubtitleError(""); actions.removeSubtitle(episode); }} />
    <div className="movie-form-actions">
      {canAct(episode, "edit") && <Button type="submit" disabled={disabled}>保存单集草稿</Button>}
      {canAct(episode, "publish") && (episode.status === "draft" ? <Button type="submit" value="publish" disabled={disabled || !!selectionError}>发布单集</Button> : <Button disabled={disabled} onClick={() => actions.transition(episode, "publish")}>原样发布单集</Button>)}
      {canAct(episode, "archive") && <Button disabled={disabled} onClick={() => actions.transition(episode, "archive")}>归档单集</Button>}
      {canAct(episode, "draft") && <Button disabled={disabled} onClick={() => actions.transition(episode, "draft")}>单集转为草稿</Button>}
      {canAct(episode, "delete") && <Button variant="danger" disabled={disabled} onClick={() => actions.remove(episode)}>删除单集</Button>}
    </div>
  </form>;
}
