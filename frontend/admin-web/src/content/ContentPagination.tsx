import { pageCount, PaginationControls } from "@movie-harbor/ui";

// 定义分页组件所需数据和回调，在渲染内容分页时使用。
type Props = {
  page: number;
  size: number;
  total: number;
  disabled: boolean;
  onPage: (page: number) => void;
};

// 展示内容分页并转发页码选择，在列表需要翻页时使用。
export function ContentPagination({ page, size, total, disabled, onPage }: Props) {
  const totalPages = pageCount(total, size);
  return <nav className="content-pagination" aria-label="内容分页">
    <span className="content-pagination__summary">共 {total} 条 · 第 {page}/{totalPages} 页</span>
    <div className="content-pagination__controls">
      <PaginationControls page={page} totalPages={totalPages} disabled={disabled} onPage={onPage} />
    </div>
  </nav>;
}
