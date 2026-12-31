import { useId, useState } from "react";
import type { CastMember, ScreenInfo } from "@movie-harbor/api-client";

// 有经过后端校验的豆瓣条目时提供来源链接。
export function DoubanRating({ info }: { info?: ScreenInfo | null }) {
  if (info?.douban_rating == null) return null;
  const label = `豆瓣 ${info.douban_rating.toFixed(1)}`;
  return <span className="detail-rating">
    {info.douban_url ? <a href={info.douban_url} target="_blank" rel="noreferrer">{label}</a> : label}
  </span>;
}

const INITIAL_CREDITS_COUNT = 5;

function CreditGroup({ label, people }: { label: string; people: CastMember[] }) {
  const [expanded, setExpanded] = useState(false);
  if (!people.length) return null;
  const visible = expanded ? people : people.slice(0, INITIAL_CREDITS_COUNT);
  return <div className="detail-credit-group">
    <dt>{label}</dt>
    <dd>
      <ul className="detail-people" aria-label={`${label}名单`}>
        {visible.map(({ name, character }, index) => <li className="detail-person" key={index}>
          <span>{name}</span>
          {character && <small>饰 {character}</small>}
        </li>)}
        {people.length > INITIAL_CREDITS_COUNT && <li className="detail-credit-action" key="toggle">
          <button type="button" className="pill" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
            {expanded ? "收起" : "显示更多"}
          </button>
        </li>}
      </ul>
    </dd>
  </div>;
}

export function Credits({ info }: { info?: ScreenInfo | null }) {
  const heading = useId();
  const directors = info?.directors ?? [];
  const writers = info?.writers ?? [];
  const cast = info?.cast ?? [];
  if (directors.length + writers.length + cast.length === 0) return null;
  return <section className="detail-credits" aria-labelledby={heading}>
    <h2 id={heading}>演职人员</h2>
    <dl>
      <CreditGroup label="导演" people={directors.map((name) => ({ name }))} />
      <CreditGroup label="编剧" people={writers.map((name) => ({ name }))} />
      <CreditGroup label="演员" people={cast} />
    </dl>
  </section>;
}
