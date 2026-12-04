import { useEffect, useId, useRef, useState } from "react";
import type { SeasonResponse, SeriesResponse } from "@movie-harbor/api-client";
import { Button, Field, seasonDisplayName } from "@movie-harbor/ui";
import { EpisodeRow, type EpisodeActions } from "./EpisodeRow";
import { canChangeSeason, canRenameSeason, knownStatus, permits } from "./permissions";

// 展示待创建单集输入，在新增季或单集草稿时使用。
function NewEpisode({ number, disabled, create, remove, changeNumber }: { number: number; disabled: boolean; create: (number: number, name: string) => Promise<boolean>; remove: () => void; changeNumber: (number: number) => void }) {
  const [name, setName] = useState(""); const [value, setValue] = useState(String(number));
  return <form className="series-episode" aria-label="新单集草稿" onSubmit={(e) => { /* 名称非空时请求创建，只有成功保存才移除本地待建表单，失败保留输入。 */ e.preventDefault(); if (name.trim()) void create(Number(value), name).then((saved) => { if (saved) remove(); }); }}>
    <div className="movie-inline-fields"><Field label="集序号" className="movie-field-short"><input type="number" min="1" required disabled={disabled} value={value} onChange={(e) => { /* 同步本地输入与待建列表序号，使下一集编号计算包含此项。 */ setValue(e.target.value); changeNumber(Number(e.target.value)); }} /></Field><Field label="单集名称" className="movie-field-medium"><input required disabled={disabled} value={name} placeholder="请输入名称" onChange={(e) => setName(e.target.value)} /></Field></div>
    <p>保存单集草稿后可填写时长并上传视频。</p>
    <div className="movie-form-actions"><Button type="submit" disabled={disabled}>保存单集草稿</Button><Button variant="danger" disabled={disabled} onClick={remove}>移除未保存单集</Button></div>
  </form>;
}
// 展示一季及其单集操作，在渲染剧集层级时使用。
export function SeasonCard({ series, season, disabled, initialEpisode, expanded, onToggle, actions, create, update, remove }: {
  series: SeriesResponse; season: SeasonResponse; disabled: boolean; initialEpisode: boolean; actions: EpisodeActions;
  expanded: boolean; onToggle: () => void;
  create: (number: number, name: string) => Promise<boolean>; update: (number: number, name?: string | null) => void; remove: () => void;
}) {
  const [number, setNumber] = useState(String(season.number));
  const [name, setName] = useState(season.name ?? "");
  const title = seasonDisplayName(season.number, season.name);
  const [drafts, setDrafts] = useState<{ key: number; number: number }[]>(initialEpisode ? [{ key: 0, number: 1 }] : []);
  const next = useRef(1);
  const bodyId = useId();
  useEffect(() => setNumber(String(season.number)), [season.number]);
  useEffect(() => setName(season.name ?? ""), [season.name]);
  const canAdd = knownStatus(series.status) && permits(series, "add_episode") && permits(season, "add_episode");
  return <article className="series-season" aria-label={title}>
    <div className="series-season-summary">
      <button type="button" className="series-season-toggle" aria-expanded={expanded} aria-controls={bodyId} aria-label={`${expanded ? "折叠" : "展开"}${title}`} onClick={onToggle}><span aria-hidden="true">{expanded ? "⌄" : "›"}</span></button>
      <h3>{title}</h3>
      <span className="series-season-count">{season.episodes.length} 集</span>
    </div>
    <div id={bodyId} className="series-season-body" hidden={!expanded}>
      <div className="series-season-controls">
        <form className="movie-inline-fields series-season-number-form" onSubmit={(e) => { /* 提交季号给父编辑器，由其按权限和父级版本执行写入。 */ e.preventDefault(); update(Number(number)); }}>
          <Field label="季序号" className="movie-field-short"><input type="number" min="1" required value={number} disabled={disabled || !canChangeSeason(series, season, "edit")} onChange={(e) => setNumber(e.target.value)} /></Field>
          <Button className="series-season-action" type="submit" disabled={disabled || !canChangeSeason(series, season, "edit")}>保存季序号</Button>
        </form>
        <Button className="series-season-action" variant="danger" disabled={disabled || !canChangeSeason(series, season, "delete")} onClick={remove}>删除本季</Button>
      </div>
      <form className="movie-inline-fields series-season-number-form" onSubmit={(event) => {
        // 单独保存名称时使用已保存季序号，避免同时提交尚未保存的改号。
        event.preventDefault();
        if (canRenameSeason(series, season)) update(season.number, name.trim() || null);
      }}>
        <Field label="季名称" className="movie-field-medium"><input placeholder={seasonDisplayName(season.number)} value={name} disabled={disabled || !canRenameSeason(series, season)} onChange={(event) => setName(event.target.value)} /></Field>
        <Button className="series-season-action" type="submit" disabled={disabled || !canRenameSeason(series, season)}>保存季名称</Button>
      </form>
      {!canChangeSeason(series, season, "edit") && <p>存在已发布单集或权限受限，季序号与删除已锁定。</p>}
      {season.episodes.map((episode) => <EpisodeRow key={episode.id} episode={episode} disabled={disabled || !knownStatus(series.status)} actions={actions} />)}
      {drafts.map((draft) => <NewEpisode key={draft.key} number={draft.number} disabled={disabled || !canAdd} create={create} changeNumber={(number) => setDrafts((values) => values.map((value) => value.key === draft.key ? { ...value, number } : value))} remove={() => setDrafts((values) => values.filter((v) => v.key !== draft.key))} />)}
      <Button disabled={disabled || !canAdd} onClick={() => setDrafts((values) => [...values, { key: next.current++, number: Math.max(0, ...season.episodes.map((e) => e.number), ...values.map((e) => e.number)) + 1 }])}>添加一集</Button>
    </div>
  </article>;
}
