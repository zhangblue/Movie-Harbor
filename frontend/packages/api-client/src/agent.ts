import { apiRequest, requiredResponse } from "./http";
import type { AgentAccountRole, AgentAuditAccount, AgentAuditDateRange, AgentAuditHistory, AgentHistory, AgentReply } from "./types";

// 普通用户助手将页面已确认的账号绑定到此次请求，服务端仍以 Cookie 鉴权。
function viewerAgentHeaders(role: AgentAccountRole, viewerId?: string): HeadersInit | undefined {
  return role === "viewer" && viewerId !== undefined ? { "X-MH-Agent-Viewer-Id": viewerId } : undefined;
}

// 使用对应会话的同源接口发送消息，提供锚点时由服务端复核并加载该查询。
export async function chatWithAgent(role: AgentAccountRole, message: string, searchTurnId?: string, viewerId?: string): Promise<AgentReply> {
  return requiredResponse(await apiRequest<AgentReply, { message: string; search_turn_id?: string }>(`/api/${role}/agent/chat`, {
    method: "POST", headers: viewerAgentHeaders(role, viewerId), json: { message, search_turn_id: searchTurnId },
  }));
}

// 打开聊天框或翻页时，获取个人问答；首屏可携带标签页保留的搜索锚点。
export async function listAgentHistory(role: AgentAccountRole, before?: string, searchTurnId?: string, viewerId?: string): Promise<AgentHistory> {
  return requiredResponse(await apiRequest<AgentHistory>(`/api/${role}/agent/history`, {
    headers: viewerAgentHeaders(role, viewerId), query: { before, search_turn_id: searchTurnId },
  }));
}

// 在管理员打开审阅页时获取有对话的账号及其轮数。
export async function listAgentAuditAccounts(): Promise<AgentAuditAccount[]> {
  return requiredResponse(await apiRequest<AgentAuditAccount[]>("/api/admin/agent/audit/accounts"));
}

// 在管理员选择账号、应用日期范围或翻页时获取匹配的问答。
export async function listAgentAudit(account: AgentAuditAccount, before?: string, dates?: AgentAuditDateRange): Promise<AgentAuditHistory> {
  return requiredResponse(await apiRequest<AgentAuditHistory>("/api/admin/agent/audit", {
    query: { account_id: account.id, account_role: account.account_role, before, start_at: dates?.startAt, end_before: dates?.endBefore },
  }));
}
