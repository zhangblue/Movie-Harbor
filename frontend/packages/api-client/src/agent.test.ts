import { afterEach, expect, it, vi } from "vitest";
import { chatWithAgent, listAgentHistory } from "./agent";

// 恢复网络实现，避免助手契约测试影响其他客户端请求。
afterEach(() => { vi.unstubAllGlobals(); });

// 请求只有在提供活动轮次时才附加锚点，旧版翻页游标保持原有含义。
it("仅在提供时将搜索轮次传给聊天和历史接口", async () => {
  // 拦截同源请求以验证浏览器实际发送的地址与 JSON。
  const fetch = vi.fn(async (_url: string, _options: RequestInit) => Response.json({}));
  vi.stubGlobal("fetch", fetch);

  await chatWithAgent("viewer", "找电影");
  await chatWithAgent("admin", "第二部讲什么", "27");
  await listAgentHistory("viewer");
  await listAgentHistory("viewer", undefined, "27");
  await listAgentHistory("admin", "20");

  expect(fetch.mock.calls.map(([url]) => url)).toEqual([
    "/api/viewer/agent/chat",
    "/api/admin/agent/chat",
    "/api/viewer/agent/history",
    "/api/viewer/agent/history?search_turn_id=27",
    "/api/admin/agent/history?before=20",
  ]);
  expect(JSON.parse(String(fetch.mock.calls[0][1].body))).toEqual({ message: "找电影" });
  expect(JSON.parse(String(fetch.mock.calls[1][1].body))).toEqual({ message: "第二部讲什么", search_turn_id: "27" });
});
