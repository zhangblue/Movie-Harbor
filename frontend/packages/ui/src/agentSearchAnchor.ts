import type { AgentAccountRole } from "@movie-harbor/api-client";

// 使用角色与账号标识隔离同源的后台和公开站搜索。
export function agentSearchStorageKey(role: AgentAccountRole, accountId: string): string {
  return `movie-harbor:agent-search:${role}:${encodeURIComponent(accountId)}`;
}

// 打开浮窗时读取本标签页的锚点；浏览器禁止存储时由浮窗保留内存引用。
export function readAgentSearchAnchor(key: string): string | undefined {
  try { return window.sessionStorage.getItem(key) ?? undefined; }
  catch { return undefined; }
}

// 搜索更新或失效时只写入或移除轮次标识，恢复时仍须由后端校验。
export function writeAgentSearchAnchor(key: string, anchor?: string) {
  try {
    if (anchor === undefined) window.sessionStorage.removeItem(key);
    else window.sessionStorage.setItem(key, anchor);
  } catch { /* 浏览器禁止会话存储时，当前浮窗仍可在内存维护搜索。 */ }
}

// 应用在退出或切换账号时移除原账号在当前标签页持有的引用。
export function clearAgentSearchAnchor(role: AgentAccountRole, accountId?: string) {
  if (accountId) writeAgentSearchAnchor(agentSearchStorageKey(role, accountId));
}
