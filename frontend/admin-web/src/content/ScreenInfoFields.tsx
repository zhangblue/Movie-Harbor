import type { CastMember, ScreenInfo } from "@movie-harbor/api-client";
import { Button, Field } from "@movie-harbor/ui";

// 按输入控件保留原始文字，提交前再转换为已校验的资料结构。
type CreditRow = CastMember & { photo?: string; rowId: number };

let nextRowId = 0;

function newRow(name = "", character?: string | null, photo?: string): CreditRow {
  return { name, character, photo, rowId: nextRowId++ };
}

export interface ScreenInfoForm {
  rating: string;
  doubanUrl: string;
  directors: CreditRow[];
  writers: CreditRow[];
  cast: CreditRow[];
  creditsSourceUrl: string;
}

// 打开编辑器时把已有资料映射到输入框，旧记录使用空白默认值。
export function screenInfoForm(info?: ScreenInfo | null): ScreenInfoForm {
  return {
    rating: info?.douban_rating?.toFixed(1) ?? "",
    doubanUrl: info?.douban_url ?? "",
    directors: (info?.directors ?? []).map((name, index) => ({ name, rowId: -1 - index, photo: info?.credit_photos?.[name] })),
    writers: (info?.writers ?? []).map((name, index) => ({ name, rowId: -1 - index, photo: info?.credit_photos?.[name] })),
    cast: (info?.cast ?? []).map(({ name, character }, index) => ({ name, character, rowId: -1 - index, photo: info?.credit_photos?.[name] })),
    creditsSourceUrl: info?.credits_source_url ?? "",
  };
}

// 表单所有字段都显式提交，使删去的评分、人员与链接可以独立清空。
export function screenInfoRequest(form: ScreenInfoForm): ScreenInfo {
  return {
    douban_rating: form.rating === "" ? null : Number(form.rating),
    douban_url: form.doubanUrl.trim() || null,
    directors: form.directors.map(({ name }) => name.trim()).filter(Boolean),
    writers: form.writers.map(({ name }) => name.trim()).filter(Boolean),
    cast: form.cast.filter((person) => person.name.trim() || person.character?.trim()).map((person) => ({
      name: person.name.trim(),
      character: person.character?.trim() || null,
    })),
    credit_photos: Object.fromEntries([...form.directors, ...form.writers, ...form.cast]
      .flatMap(({ name, photo }) => name.trim() && photo ? [[name.trim(), photo]] : [])),
    credits_source_url: form.creditsSourceUrl.trim() || null,
  };
}

// 电影与剧集共用名单编辑器，保留已有角色和照片资料。
export function ScreenInfoFields({ value, onChange, disabled, creditsOnly = false }: {
  value: ScreenInfoForm; onChange: (value: ScreenInfoForm) => void; disabled: boolean; creditsOnly?: boolean;
}) {
  return <fieldset className="screen-info-fields movie-field-wide" disabled={disabled}>
    {!creditsOnly && <legend>评分和演职人员（选填）</legend>}
    {!creditsOnly && <div className="movie-inline-fields">
      <Field label="豆瓣评分" className="movie-field-short">
        <input type="number" inputMode="decimal" min="0" max="10" step="0.1"
          value={value.rating} onChange={(event) => onChange({ ...value, rating: event.target.value })} />
      </Field>
      <Field label="豆瓣条目链接">
        <input type="url" maxLength={2048} value={value.doubanUrl}
          onChange={(event) => onChange({ ...value, doubanUrl: event.target.value })} />
      </Field>
    </div>}
    <details className="credits-fields" onInvalidCapture={(event) => { event.currentTarget.open = true; }}>
      <summary>演职人员（选填）</summary>
      {([["directors", "导演"], ["writers", "编剧"], ["cast", "演员"]] as const).map(([key, label]) => (
        <section className="credits-fields__group" key={key} aria-label={label}>
          <h3>{label}</h3>
          {value[key].map((person, index) => {
            const update = (change: Partial<CreditRow>) => onChange({
              ...value,
              [key]: value[key].map((row) => row.rowId === person.rowId ? { ...row, ...change } : row),
            });
            return <div className="screen-info-cast-row" key={person.rowId}>
              <Field label={`${label} ${index + 1} 姓名`}>
                <input maxLength={120} required={Boolean(person.character?.trim() || person.photo)}
                  value={person.name} onChange={(event) => update({ name: event.target.value })} />
              </Field>
              <Button type="button" aria-label={`移除${label} ${index + 1}`}
                onClick={() => onChange({ ...value, [key]: value[key].filter((row) => row.rowId !== person.rowId) })}>移除</Button>
            </div>;
          })}
          <Button type="button" disabled={value[key].length >= 20}
            onClick={() => onChange({ ...value, [key]: [...value[key], newRow()] })}>添加{label}</Button>
        </section>
      ))}
      <Field label="演职人员来源链接">
        <input type="url" maxLength={2048} value={value.creditsSourceUrl}
          onChange={(event) => onChange({ ...value, creditsSourceUrl: event.target.value })} />
      </Field>
    </details>
  </fieldset>;
}
