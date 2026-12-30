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

// 普通用户可用已知身份绑定聊天和历史请求，管理员与旧客户端继续使用原契约。
it("仅为指定身份的普通用户助手请求发送身份请求头", async () => {
  // 记录请求头，验证身份与其他查询参数独立发送。
  const fetch = vi.fn(async (_url: string, _options: RequestInit) => Response.json({}));
  vi.stubGlobal("fetch", fetch);
  await chatWithAgent("viewer", "找电影", "27", "viewer-a");
  await listAgentHistory("viewer", "25", undefined, "viewer-a");
  await chatWithAgent("admin", "找电影", undefined, "harbor-admin");
  await listAgentHistory("viewer");
  expect(fetch.mock.calls.map(([, options]) => new Headers(options.headers).get("X-MH-Agent-Viewer-Id")))
    .toEqual(["viewer-a", "viewer-a", null, null]);
});
