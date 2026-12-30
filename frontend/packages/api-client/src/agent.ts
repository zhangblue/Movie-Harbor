import { apiRequest, requiredResponse } from "./http";
import type { AgentAccountRole, AgentAuditAccount, AgentAuditDateRange, AgentAuditHistory, AgentHistory, AgentReply } from "./types";

// 使用对应会话的同源接口发送消息，提供锚点时由服务端复核并加载该查询。
export async function chatWithAgent(role: AgentAccountRole, message: string, searchTurnId?: string): Promise<AgentReply> {
  return requiredResponse(await apiRequest<AgentReply, { message: string; search_turn_id?: string }>(`/api/${role}/agent/chat`, {
    method: "POST", json: { message, search_turn_id: searchTurnId },
  }));
}

// 打开聊天框或翻页时，获取个人问答；首屏可携带标签页保留的搜索锚点。
export async function listAgentHistory(role: AgentAccountRole, before?: string, searchTurnId?: string): Promise<AgentHistory> {
  return requiredResponse(await apiRequest<AgentHistory>(`/api/${role}/agent/history`, { query: { before, search_turn_id: searchTurnId } }));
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
