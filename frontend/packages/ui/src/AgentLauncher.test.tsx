import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ApiError, chatWithAgent, listAgentHistory, type AgentReply } from "@movie-harbor/api-client";
import { AgentLauncher } from "./AgentLauncher";

vi.mock("@movie-harbor/api-client", async (load) => ({
  ...await load<typeof import("@movie-harbor/api-client")>(),
  chatWithAgent: vi.fn(),
  listAgentHistory: vi.fn(),
}));

const onExpired = vi.fn();
const viewer = { role: "viewer", accountId: "viewer-a", sessionKey: 1, onExpired } as const;
const key = "movie-harbor:agent-search:viewer:viewer-a";
const invalid = "这批搜索结果已不可用，请重新搜索。";
const batch = {
  turn_id: "21", summary: "科幻 · 2021 年起", page: 2, size: 3, has_more: false,
  cards: [
    { name: "遥远星河", synopsis: "一支远航船队失去联系。", is_private: true, year: 2021,
      duration_seconds: 3600, poster_url: null, genres: [{ id: "genre-a", name: "科幻" }],
      playback: { kind: "movie", movie_id: "movie-a" } },
    null,
    { name: "火星纪事", synopsis: "", is_private: false, year: null, duration_seconds: null,
      poster_url: "/media/series-poster", genres: [], playback: { kind: "series", series_id: "series-a", episode_id: "episode-b" } },
  ],
} satisfies NonNullable<AgentReply["search"]>;

// 每项用例从独立的标签页会话及可用的空历史开始。
beforeEach(() => {
  vi.resetAllMocks();
  sessionStorage.clear();
  vi.mocked(listAgentHistory).mockResolvedValue({ items: [], next: null });
});

// 恢复替换过的浏览器状态，避免标签页模拟影响其他用例。
afterEach(() => { cleanup(); vi.unstubAllGlobals(); vi.restoreAllMocks(); });

// 让请求在测试主动完成前保持等待，以观察加载和身份切换。
function pendingReply() {
  let resolve!: (reply: AgentReply) => void;
  let reject!: (cause: Error) => void;
  const promise = new Promise<AgentReply>((accept, decline) => { resolve = accept; reject = decline; });
  return { promise, resolve, reject };
}

// 通过实际入口打开浮窗，等待首次恢复结束再尝试发送。
async function open() {
  fireEvent.click(screen.getByRole("button", { name: "影片助手" }));
  const dialog = screen.getByRole("dialog", { name: "影片助手" });
  await within(dialog).findByLabelText("消息");
  return within(dialog);
}

// 从消息输入发送追问，调用真实浮窗逻辑。
function send(message: string) {
  fireEvent.change(screen.getByLabelText("消息"), { target: { value: message } });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
}

// 恢复历史超出当前页的活动锚点，并保留不可用位置与电影、剧集播放链接。
it("按标签页锚点恢复可用卡片及缺失条目的原序号", async () => {
  sessionStorage.setItem(key, "21");
  vi.mocked(listAgentHistory).mockResolvedValue({ items: [], next: null, active_search: batch });
  render(<AgentLauncher {...viewer} />);
  const dialog = await open();
  const results = await dialog.findByRole("region", { name: "当前搜索结果" });
  const cards = within(results).getAllByRole("listitem");
  expect(listAgentHistory).toHaveBeenCalledWith("viewer", undefined, "21", "viewer-a");
  expect(within(cards[0]).getByRole("link", { name: "查看遥远星河详情" }).getAttribute("href")).toBe("/movies/movie-a");
  expect(within(cards[0]).getByRole("link", { name: "播放遥远星河" }).getAttribute("href")).toBe("/movies/movie-a/play");
  expect(cards[0].querySelector(".poster-blank")).not.toBeNull();
  expect(cards[0].textContent).toContain("60 分钟");
  expect(cards[0].textContent).toContain("私密");
  expect(cards[1].textContent).toContain("影片已不可用");
  expect(within(cards[1]).queryByRole("link")).toBeNull();
  expect(within(cards[2]).getByRole("link", { name: "查看火星纪事详情" }).getAttribute("href")).toBe("/series/series-a");
  expect(within(cards[2]).getByRole("link", { name: "从第一集播放火星纪事" }).getAttribute("href"))
    .toBe("/series/series-a/play/episode-b");
  expect(within(cards[2]).getByRole("img", { name: "火星纪事海报" })).toBeTruthy();
  expect(results.textContent).toContain("科幻 · 2021 年起");
  expect(results.textContent).toContain("已到最后一批");
  expect(results.textContent).not.toMatch(/共 .*部/);
});

// 窄视口浮窗可用，链接保留原生键盘焦点，退出浮窗时归还焦点。
it("允许在手机宽度下用键盘访问卡片并关闭浮窗", async () => {
  vi.stubGlobal("innerWidth", 320);
  vi.mocked(listAgentHistory).mockResolvedValue({ items: [], next: null, active_search: batch });
  render(<AgentLauncher {...viewer} />);
  const user = userEvent.setup();
  await user.tab();
  await user.keyboard("{Enter}");
  await screen.findByRole("region", { name: "当前搜索结果" });
  const panel = screen.getByRole("dialog");
  vi.spyOn(panel, "getBoundingClientRect").mockReturnValue(new DOMRect(8, 72, 304, 420));
  await user.tab();
  await user.keyboard("{ArrowRight}");
  expect(panel.style.left).toBe("8px");
  await user.tab();
  await user.tab();
  expect(document.activeElement).toBe(screen.getByRole("link", { name: "查看遥远星河详情" }));
  await user.tab();
  expect(document.activeElement).toBe(screen.getByRole("link", { name: "播放遥远星河" }));
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(document.activeElement).toBe(screen.getByRole("button", { name: "影片助手" }));
});

// 普通回复和失败请求使用同一锚点，只有成功的新搜索（含零结果）更新它。
it("下一轮与重试沿用锚点，只有新的搜索批次推进锚点", async () => {
  vi.mocked(listAgentHistory).mockResolvedValue({ items: [], next: null, active_search: batch });
  const deferred = pendingReply();
  vi.mocked(chatWithAgent)
    .mockImplementationOnce(() => deferred.promise)
    .mockResolvedValueOnce({ id: "22", reply: "这是详情。" })
    .mockResolvedValueOnce({ id: "23", reply: "没有匹配影片。", search: { ...batch, turn_id: "23", page: 1, cards: [], total: 0 } })
    .mockResolvedValueOnce({ id: "24", reply: "请补充条件。" });
  render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByRole("region", { name: "当前搜索结果" });
  send("第二部讲什么");
  expect(screen.getByText("正在处理…")).toBeTruthy();
  expect(screen.getByRole("link", { name: "查看遥远星河详情" })).toBeTruthy();
  await act(async () => { deferred.reject(new Error("network")); });
  expect(screen.getByRole("alert").textContent).toContain("重试");
  expect((screen.getByLabelText("消息") as HTMLTextAreaElement).value).toBe("第二部讲什么");
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  await screen.findByText("这是详情。");
  send("只看 2022 年的");
  const zero = await screen.findByText("共 0 部");
  expect(zero.closest("section")?.textContent).toContain("没有匹配影片");
  send("去掉年份");
  await screen.findByText("请补充条件。");
  expect(chatWithAgent).toHaveBeenNthCalledWith(1, "viewer", "第二部讲什么", "21", "viewer-a");
  expect(chatWithAgent).toHaveBeenNthCalledWith(2, "viewer", "第二部讲什么", "21", "viewer-a");
  expect(chatWithAgent).toHaveBeenNthCalledWith(3, "viewer", "只看 2022 年的", "21", "viewer-a");
  expect(chatWithAgent).toHaveBeenNthCalledWith(4, "viewer", "去掉年份", "23", "viewer-a");
  expect(sessionStorage.getItem(key)).toBe("23");
});

// 请求明确失效时清除活动批次，保留供恢复复核的引用；聊天提示只展示一次。
it("停用聊天已失效的锚点并直接显示服务端回复", async () => {
  vi.mocked(listAgentHistory).mockResolvedValue({ items: [{
    id: "21", account: "viewer-a", account_role: "viewer", prompt: "找科幻", reply: "已查找。",
    created_at: "", search: batch,
  }], next: null, active_search: batch });
  vi.mocked(chatWithAgent)
    .mockResolvedValueOnce({ id: "22", reply: invalid, search_notice: invalid })
    .mockResolvedValueOnce({ id: "23", reply: "开始新的搜索。" });
  render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByRole("region", { name: "当前搜索结果" });
  send("再来一些");
  await screen.findByText(invalid);
  expect(screen.getAllByText(invalid)).toHaveLength(1);
  expect(screen.queryByRole("link", { name: "查看遥远星河详情" })).toBeNull();
  expect(sessionStorage.getItem(key)).toBe("21");
  send("查找新片");
  await screen.findByText("开始新的搜索。");
  expect(chatWithAgent).toHaveBeenLastCalledWith("viewer", "查找新片", undefined, "viewer-a");
});

// 后端明确拒绝恢复时保留旧文本记录与待核验引用，并移除同一次查询的卡片。
it("展示服务端的恢复提示并停用过期的本地锚点", async () => {
  sessionStorage.setItem(key, "21");
  vi.mocked(listAgentHistory).mockResolvedValue({ items: [{
    id: "21", account: "viewer-a", account_role: "viewer", prompt: "找科幻", reply: "已查找。",
    created_at: "", search: batch,
  }], next: null, search_notice: invalid });
  render(<AgentLauncher {...viewer} />);
  await open();
  expect((await screen.findByText(invalid)).getAttribute("role")).toBe("status");
  expect(screen.getByText("已查找。")).toBeTruthy();
  expect(screen.queryByRole("link", { name: "查看遥远星河详情" })).toBeNull();
  expect(sessionStorage.getItem(key)).toBe("21");
});

// 使用两个窗口各自的会话存储模拟同账号在两个标签页打开、分别查询后刷新。
it("在两个同账号标签页中保留各自最近的查询", async () => {
  const firstStorage = sessionStorage;
  // JSDOM 的同源 iframe 共用存储，独立存储用 Map 实现会话存储的读写边界。
  const tab = new Map<string, string>();
  const otherStorage = {
    // 恢复第二个标签页时只读取该页的搜索引用。
    getItem: (name: string) => tab.get(name) ?? null,
    // 保存第二个标签页推进后的独立引用。
    setItem: (name: string, value: string) => { tab.set(name, value); },
    // 删除第二个标签页失效的独立引用。
    removeItem: (name: string) => { tab.delete(name); },
  };
  vi.mocked(listAgentHistory)
    .mockResolvedValueOnce({ items: [], next: null, active_search: batch })
    .mockResolvedValueOnce({ items: [], next: null, active_search: { ...batch, turn_id: "31" } })
    .mockResolvedValueOnce({ items: [], next: null, active_search: batch });
  const first = render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByText(batch.summary);
  first.unmount();
  vi.stubGlobal("sessionStorage", otherStorage);
  const other = render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByText(batch.summary);
  other.unmount();
  vi.stubGlobal("sessionStorage", firstStorage);
  render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByText(batch.summary);
  expect(firstStorage.getItem(key)).toBe("21");
  expect(otherStorage.getItem(key)).toBe("31");
  expect(listAgentHistory).toHaveBeenNthCalledWith(2, "viewer", undefined, undefined, "viewer-a");
  expect(listAgentHistory).toHaveBeenNthCalledWith(3, "viewer", undefined, "21", "viewer-a");
});

// 切换身份时仅保留新账号的结果和锚点，旧请求不能重新写入已清理的存储。
it("退出时清除锚点并丢弃上一身份的迟到回复", async () => {
  const stale = pendingReply();
  vi.mocked(listAgentHistory)
    .mockResolvedValueOnce({ items: [], next: null, active_search: batch })
    .mockResolvedValueOnce({ items: [], next: null, active_search: { ...batch, turn_id: "31", cards: [] } });
  vi.mocked(chatWithAgent).mockImplementationOnce(() => stale.promise);
  const view = render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByText(batch.summary);
  send("再来一些");
  view.rerender(<AgentLauncher {...viewer} accountId={undefined} enabled={false} sessionKey={2} />);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(sessionStorage.getItem(key)).toBeNull();
  view.rerender(<AgentLauncher {...viewer} accountId="viewer-b" sessionKey={3} />);
  await open();
  await screen.findByText(batch.summary);
  await act(async () => { stale.resolve({ id: "22", reply: "迟到的旧回复", search: { ...batch, turn_id: "22" } }); });
  expect(screen.queryByText("迟到的旧回复")).toBeNull();
  expect(screen.queryByRole("link", { name: "查看遥远星河详情" })).toBeNull();
  expect(sessionStorage.getItem(key)).toBeNull();
  expect(sessionStorage.getItem("movie-harbor:agent-search:viewer:viewer-b")).toBe("31");
});

// 旧会话迟到的认证错误不得把刚打开浮窗的新身份再次登出。
it("忽略上一身份的迟到 401", async () => {
  const stale = pendingReply();
  vi.mocked(chatWithAgent).mockImplementationOnce(() => stale.promise);
  const view = render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByText("可以问我「片库里有哪些影片？」");
  send("找电影");
  view.rerender(<AgentLauncher {...viewer} accountId="viewer-b" sessionKey={2} />);
  await open();
  await act(async () => { stale.reject(new ApiError(401, "Unauthorized", "expired", undefined)); });
  expect(onExpired).not.toHaveBeenCalled();
  expect(screen.getByRole("dialog")).toBeTruthy();
});

// 标签页存储被禁用时，活动搜索仍能用于同一浮窗及重新打开后的追问。
it("在浏览器禁止会话存储时保留内存锚点", async () => {
  // 模拟浏览器拒绝访问 sessionStorage 属性的隐私设置。
  vi.spyOn(window, "sessionStorage", "get").mockImplementation(() => { throw new DOMException("blocked", "SecurityError"); });
  vi.mocked(listAgentHistory).mockResolvedValue({ items: [], next: null, active_search: batch });
  vi.mocked(chatWithAgent).mockResolvedValue({ id: "22", reply: "已查详情。" });
  render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByText(batch.summary);
  fireEvent.click(screen.getByRole("button", { name: "关闭影片助手" }));
  await open();
  await screen.findByText(batch.summary);
  send("第一部讲什么");
  await screen.findByText("已查详情。");
  expect(listAgentHistory).toHaveBeenNthCalledWith(2, "viewer", undefined, "21", "viewer-a");
  expect(chatWithAgent).toHaveBeenCalledWith("viewer", "第一部讲什么", "21", "viewer-a");
});

// 校验期间关闭浮窗时，迟到的通过结果不能触发翻页或发送请求。
it.each(["翻页", "发送"])("%s 等待校验时关闭浮窗会终止后续请求", async (action) => {
  vi.mocked(listAgentHistory).mockResolvedValueOnce({ items: [], next: "17" });
  let finish!: (valid: boolean) => void;
  const pending = new Promise<boolean>((resolve) => { finish = resolve; });
  const validateSession = vi.fn().mockResolvedValueOnce(true).mockReturnValueOnce(pending);
  render(<AgentLauncher {...viewer} validateSession={validateSession} />);
  const dialog = await open();
  const older = await dialog.findByRole("button", { name: "更早的对话" });
  if (action === "翻页") fireEvent.click(older);
  else send("还有哪些电影");
  expect(validateSession).toHaveBeenCalledTimes(2);
  fireEvent.click(dialog.getByRole("button", { name: "关闭影片助手" }));
  await act(async () => { finish(true); });
  expect(listAgentHistory).toHaveBeenCalledTimes(1);
  expect(chatWithAgent).not.toHaveBeenCalled();
});

// 首屏临时故障后，重试必须使用原引用，成功前不允许发送脱离上下文的消息。
it("历史重新载入前禁用发送，并使用同一个锚点重试", async () => {
  sessionStorage.setItem(key, "21");
  vi.mocked(listAgentHistory)
    .mockRejectedValueOnce(new Error("history unavailable"))
    .mockResolvedValueOnce({ items: [], next: null, active_search: batch });
  render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByRole("alert");
  expect((screen.getByLabelText("消息") as HTMLTextAreaElement).disabled).toBe(true);
  expect((screen.getByRole("button", { name: "发送" }) as HTMLButtonElement).disabled).toBe(true);
  expect(sessionStorage.getItem(key)).toBe("21");
  fireEvent.click(screen.getByRole("button", { name: "重试加载对话" }));
  await screen.findByRole("region", { name: "当前搜索结果" });
  expect(vi.mocked(listAgentHistory).mock.calls).toEqual([
    ["viewer", undefined, "21", "viewer-a"], ["viewer", undefined, "21", "viewer-a"],
  ]);
  expect((screen.getByLabelText("消息") as HTMLTextAreaElement).disabled).toBe(false);
});

// 明确失效后，标签页复核同一个旧引用，重新打开助手不会跳到其他标签页的查询。
it("重新打开后仍复核已失效引用，直至新搜索替换它", async () => {
  sessionStorage.setItem(key, "21");
  vi.mocked(listAgentHistory).mockImplementation(async (_role, _before, anchor) => {
    return anchor === "21"
      ? { items: [], next: null, search_notice: invalid }
      : { items: [], next: null, active_search: { ...batch, turn_id: "99" } };
  });
  vi.mocked(chatWithAgent).mockResolvedValue({ id: "22", reply: "新搜索。", search: { ...batch, turn_id: "22" } });
  render(<AgentLauncher {...viewer} />);
  await open();
  await screen.findByText(invalid);
  fireEvent.click(screen.getByRole("button", { name: "关闭影片助手" }));
  await open();
  await screen.findByText(invalid);
  expect(screen.queryByRole("region", { name: "当前搜索结果" })).toBeNull();
  expect(listAgentHistory).toHaveBeenLastCalledWith("viewer", undefined, "21", "viewer-a");
  send("查找新片");
  await screen.findByText("新搜索。");
  expect(chatWithAgent).toHaveBeenCalledWith("viewer", "查找新片", undefined, "viewer-a");
  expect(sessionStorage.getItem(key)).toBe("22");
});
