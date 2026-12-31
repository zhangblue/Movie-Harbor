import { createMovie, createSeries, type AgentDraft } from "@movie-harbor/api-client";
import { AgentLauncher } from "@movie-harbor/ui";

// 指定管理员的锚点命名空间、会话世代和草稿操作的收尾回调。
interface AgentPageProps {
  accountName: string;
  sessionKey?: number;
  isSessionCurrent?: () => boolean;
  onExpired: () => void;
  onCreated: () => void;
}

// 在管理员页头挂载助手，并将确认操作交给已有的内容创建接口。
export function AgentPage({ accountName, sessionKey, isSessionCurrent, onExpired, onCreated }: AgentPageProps) {
  // 成功创建草稿后通知内容列表刷新，失败留给助手浮层处理。
  async function confirmDraft(draft: AgentDraft) {
    if (draft.kind === "movie") await createMovie(draft.name, false);
    else await createSeries(draft.name, false);
    if (isSessionCurrent?.() ?? true) onCreated();
  }

  return <AgentLauncher role="admin" accountId={accountName} sessionKey={sessionKey} isSessionCurrent={isSessionCurrent}
    onExpired={onExpired} onConfirmDraft={confirmDraft} />;
}
