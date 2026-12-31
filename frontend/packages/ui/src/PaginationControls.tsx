import { Button } from "./Button";
import { paginationItems } from "./pagination";

// 列表负责校正页码并提供加载状态，控件只上报选中的目标页。
interface PaginationControlsProps {
  page: number;
  totalPages: number;
  disabled: boolean;
  onPage: (page: number) => void;
}

// 在公开目录和后台列表的导航区内渲染同一组翻页按钮。
export function PaginationControls({ page, totalPages, disabled, onPage }: PaginationControlsProps) {
  return <>
    <Button compact disabled={disabled || page === 1} onClick={() => onPage(page - 1)}>上一页</Button>
    {paginationItems(page, totalPages).map((item, index) => item === "ellipsis"
      ? <span key={`ellipsis-${index}`} className="mh-pagination__ellipsis" aria-hidden="true">…</span>
      : <Button key={item} compact className="mh-pagination__page" disabled={disabled}
        aria-label={`第 ${item} 页`} aria-current={item === page ? "page" : undefined}
        onClick={() => onPage(item)}>{item}</Button>)}
    <Button compact disabled={disabled || page === totalPages} onClick={() => onPage(page + 1)}>下一页</Button>
  </>;
}
