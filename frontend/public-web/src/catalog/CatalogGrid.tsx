import type { CatalogCard } from "@movie-harbor/api-client";
import { PosterCard } from "@movie-harbor/ui";
import { PosterPrivacyBadge } from "../app/PosterPrivacyBadge";

// 由目录页渲染内容卡片网格。
export function CatalogGrid({ items }: { items: CatalogCard[] }) {
  return <ul className="catalog-grid catalog-grid--five" aria-label="影片目录">
    {items.map((item) => <li key={`${item.kind}:${item.id}`}>
      <PosterCard href={`/${item.kind === "movie" ? "movies" : "series"}/${encodeURIComponent(item.id)}`}
        title={item.name} kind={item.kind} year={item.year} posterUrl={item.poster_url}
        genres={item.genres} genreCount={item.genre_count} />
      {item.is_private && <PosterPrivacyBadge />}
    </li>)}
  </ul>;
}
