// 定义公开页主标题、可选的上方说明和站内返回链接。
interface PageHeadingProps {
  title: string;
  titleId?: string;
  eyebrow?: string;
  backHref: string;
  backLabel: string;
}

// 在观看历史、详情和播放页渲染同款标题栏，让返回入口始终在标题右侧。
export function PageHeading({ title, titleId, eyebrow, backHref, backLabel }: PageHeadingProps) {
  return <div className="page-heading">
    <div className="page-heading__copy">
      {eyebrow && <p className="eyebrow">{eyebrow}</p>}
      <h1 id={titleId}>{title}</h1>
    </div>
    <a className="pill page-heading__back" href={backHref}><span aria-hidden="true">←</span> {backLabel}</a>
  </div>;
}
