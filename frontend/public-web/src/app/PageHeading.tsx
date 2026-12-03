// 定义公开页主标题、可选的上方说明和站内返回链接。
interface PageHeadingProps {
  title: string;
  titleId?: string;
  eyebrow?: string;
  backHref: string;
  backLabel: string;
  showBackArrow?: boolean;
}

// 在观看历史、详情和播放页渲染同款标题栏，按页面需要在右侧返回入口显示箭头。
export function PageHeading({ title, titleId, eyebrow, backHref, backLabel, showBackArrow = false }: PageHeadingProps) {
  return <div className="page-heading">
    <div className="page-heading__copy">
      {eyebrow && <p className="eyebrow">{eyebrow}</p>}
      <h1 id={titleId}>{title}</h1>
    </div>
    <a className="pill page-heading__back" href={backHref}>
      {showBackArrow && <span aria-hidden="true">← </span>}{backLabel}
    </a>
  </div>;
}
