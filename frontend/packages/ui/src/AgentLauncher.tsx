import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type MouseEvent, type ReactNode, type RefObject } from "react";
import { ApiError, chatWithAgent, listAgentHistory, normalizeError, type AgentAccountRole, type AgentDraft, type AgentSearchResult, type AgentTurn, type CaughtValue } from "@movie-harbor/api-client";
import { Button } from "./Button";
import { AgentWindow } from "./AgentWindow";
import { Field } from "./Field";
import { AgentSearchResults } from "./AgentSearchResults";
import { agentSearchStorageKey, readAgentSearchAnchor, writeAgentSearchAnchor } from "./agentSearchAnchor";

// 定义页头入口需要的会话及管理员草稿处理回调。
interface AgentLauncherProps {
  role: AgentAccountRole;
  accountId?: string;
  onExpired: () => void;
  onConfirmDraft?: (draft: AgentDraft) => Promise<void>;
  enabled?: boolean;
  sessionKey?: number;
  isSessionCurrent?: () => boolean;
  validateSession?: () => Promise<boolean>;
  onFollowLink?: (event: MouseEvent<HTMLElement>) => void;
  renderTrigger?: (trigger: ReactNode) => ReactNode;
}

// 缓存同一身份世代的标签页锚点，以便存储不可用时重新打开浮窗。
interface AnchorMemory { scope: string; anchor?: string }

// 将标签页的锚点、身份世代及可用性传给浮窗内的会话组件。
interface AgentChatProps extends Pick<AgentLauncherProps, "role" | "accountId" | "onExpired" | "onConfirmDraft" | "isSessionCurrent" | "validateSession"> {
  scope: string;
  storageKey: string;
  anchorMemory: RefObject<AnchorMemory | undefined>;
}

// 提供登录后页头的助手入口，在打开时挂载浮层及独立会话界面。
export function AgentLauncher(props: AgentLauncherProps) {
  const [opened, setOpened] = useState<string>();
  const anchorMemory = useRef<AnchorMemory | undefined>(undefined);
  const storageKey = props.enabled !== false && props.accountId
    ? agentSearchStorageKey(props.role, props.accountId)
    : undefined;
  const scope = storageKey ? `${storageKey}:${props.sessionKey ?? 0}` : undefined;
  const previousSession = useRef({ scope, storageKey });
  const open = Boolean(scope && opened === scope);

  // 只在会话切换时移除上一身份的锚点；普通关闭、路由变化和刷新保留它。
  useLayoutEffect(() => {
    const previous = previousSession.current;
    if (previous.scope !== scope) {
      if (previous.storageKey) writeAgentSearchAnchor(previous.storageKey);
      anchorMemory.current = undefined;
      setOpened(undefined);
    }
    previousSession.current = { scope, storageKey };
  }, [scope, storageKey]);

  const trigger = storageKey ? <button className="mh-agent-trigger" type="button" aria-label="影片助手" aria-haspopup="dialog"
      aria-expanded={open} title="影片助手" onClick={() => setOpened(open ? undefined : scope)}>
      <svg aria-hidden="true" width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
        <path d="M12 3v3m-2-3h2m-8 7H2m20 0h-2" />
        <path d="M7 6h10a3 3 0 0 1 3 3v6a3 3 0 0 1-3 3h-5l-4 3v-3H7a3 3 0 0 1-3-3V9a3 3 0 0 1 3-3Z" />
        <path d="M9 11v1m6-1v1" />
      </svg>
    </button> : undefined;
  return <>
    {props.renderTrigger ? props.renderTrigger(trigger) : trigger}
    {open && scope && storageKey && <AgentWindow key={scope} onFollowLink={props.onFollowLink} onClose={() => setOpened(undefined)}>
      <AgentChat {...props} scope={scope} storageKey={storageKey} anchorMemory={anchorMemory} />
    </AgentWindow>}
  </>;
}

// 读取或提交个人对话前复核会话，等待期间关闭浮窗或切换账号就跳过请求。
async function requestForSession<T>(
  validateSession: AgentChatProps["validateSession"],
  isCurrent: () => boolean,
  request: () => Promise<T>,
): Promise<T | undefined> {
  if (validateSession && !(await validateSession())) return;
  if (!isCurrent()) return;
  return request();
}

// 显示当前账号问答、输入和待处理操作，供浮层打开期间使用。
function AgentChat({ role, accountId, onExpired, onConfirmDraft, scope, storageKey, anchorMemory, isSessionCurrent, validateSession }: AgentChatProps) {
  const [turns, setTurns] = useState<AgentTurn[]>([]);
  const [next, setNext] = useState<string | null>(null);
  const [input, setInput] = useState("");
  const [draft, setDraft] = useState<AgentDraft>();
  const [historyState, setHistoryState] = useState<"loading" | "error" | "ready">("loading");
  const [historyAttempt, setHistoryAttempt] = useState(0);
  const viewerId = role === "viewer" ? accountId : undefined;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [searchNotice, setSearchNotice] = useState("");
  const [search, setSearch] = useState<AgentSearchResult>();
  const [invalidAnchors, setInvalidAnchors] = useState<string[]>([]);
  const active = useRef(false);
  const scroll = useRef<HTMLDivElement>(null);
  const scrollTarget = useRef<"results" | "turn" | undefined>("results");
  const currentResults = useRef<HTMLDivElement>(null);
  const latestTurn = useRef<HTMLElement>(null);
  const requestContext = useRef({ onExpired, isSessionCurrent });

  // 更新当前应用的会话检查，并在浮窗关闭时立即忽略所有未完成的读写。
  useLayoutEffect(() => { requestContext.current = { onExpired, isSessionCurrent }; }, [onExpired, isSessionCurrent]);
  useLayoutEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);

  // 在异步步骤收尾前检查浮窗生命周期和应用会话世代。
  function isCurrent() {
    return active.current && (requestContext.current.isSessionCurrent?.() ?? true);
  }

  // 浮窗打开时由服务端复核标签页引用，历史返回前不开放输入。
  useEffect(() => {
    let ignore = false;
    const anchor = anchorMemory.current?.scope === scope
      ? anchorMemory.current.anchor
      : readAgentSearchAnchor(storageKey);
    // 每个打开周期独立核验，旧周期的响应不能写回标签页或聊天窗口。
    const current = () => !ignore && isCurrent();
    // 先验证本次打开时的引用，当前窗口校验失败时提供重试入口。
    async function restoreHistory() {
      const page = await requestForSession(validateSession, current,
        () => listAgentHistory(role, undefined, anchor, viewerId));
      if (!current()) return;
      if (!page) {
        setHistoryState("error");
        return;
      }
      setTurns(page.items);
      setNext(page.next);
      setSearch(page.active_search);
      if (page.search_notice) {
        setSearchNotice(page.search_notice);
        if (anchor) setInvalidAnchors([anchor]);
      }
      // 过期引用不能继续聊天，但保留给下次打开再次核验，避免改指其他标签页的搜索。
      const reference = page.active_search?.turn_id ?? (page.search_notice ? anchor : undefined);
      anchorMemory.current = { scope, anchor: reference };
      writeAgentSearchAnchor(storageKey, reference);
      setHistoryState("ready");
    }
    void restoreHistory().catch((cause: CaughtValue) => {
      if (!current()) return;
      if (cause instanceof ApiError && cause.status === 401) requestContext.current.onExpired();
      else setHistoryState("error");
    });
    return () => { ignore = true; };
  }, [role, scope, storageKey, anchorMemory, validateSession, viewerId, historyAttempt]);

  // 恢复时优先显示活动搜索，新回复则定位到该轮问答。
  useEffect(() => {
    if (!scrollTarget.current || !scroll.current) return;
    const target = scrollTarget.current === "results"
      ? currentResults.current ?? latestTurn.current
      : latestTurn.current;
    scroll.current.scrollTop = target?.offsetTop ?? scroll.current.scrollHeight;
  }, [turns, search]);

  // 将会话失效交给应用处理，避免保留过期用户的聊天内容。
  function showError(cause: Error, fallback: string) {
    if (!isCurrent()) return;
    if (cause instanceof ApiError && cause.status === 401) requestContext.current.onExpired();
    else if (cause instanceof ApiError && cause.status === 503) setError("影片助手暂不可用，请稍后再试。");
    else setError(fallback);
  }

  // 翻阅旧对话时继续读取当前账号的下一页。
  async function loadOlder() {
    if (!next || busy) return;
    setBusy(true);
    setError("");
    try {
      // 翻页也可能取回私密资料，沿用首屏的会话检查。
      const page = await requestForSession(validateSession, isCurrent,
        () => listAgentHistory(role, next, undefined, viewerId));
      if (!page || !isCurrent()) return;
      scrollTarget.current = undefined;
      setTurns((current) => [...current, ...page.items]);
      setNext(page.next);
    } catch (cause) {
      showError(normalizeError(cause as CaughtValue), "未能加载更早的对话。");
    } finally { if (isCurrent()) setBusy(false); }
  }

  // 发送当前输入，服务端保存后再把这一轮显示到聊天末尾。
  async function send(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const prompt = input.trim();
    if (historyState !== "ready" || busy || !prompt) return;
    setBusy(true);
    setDraft(undefined);
    setError("");
    setNotice("");
    setSearchNotice("");
    try {
      // 直到成功回复前保持旧批次可见；只有新批次或明确失效才改变引用。
      const anchor = search?.turn_id;
      const result = await requestForSession(validateSession, isCurrent,
        () => chatWithAgent(role, prompt, anchor, viewerId));
      if (!result || !isCurrent()) return;
      if (result.search_notice || result.search) {
        setSearch(result.search);
        if (result.search) {
          anchorMemory.current = { scope, anchor: result.search.turn_id };
          writeAgentSearchAnchor(storageKey, result.search.turn_id);
        }
        if (result.search_notice && anchor) setInvalidAnchors((current) => [...current, anchor]);
      }
      scrollTarget.current = "turn";
      setTurns((current) => [{
        id: result.id, account: "", account_role: role, prompt, reply: result.reply, created_at: "", search: result.search,
      }, ...current]);
      setDraft(onConfirmDraft ? result.draft : undefined);
      setInput("");
    } catch (cause) {
      showError(normalizeError(cause as CaughtValue), "未能取得回复，请稍后重试。");
    } finally { if (isCurrent()) setBusy(false); }
  }

  // 在管理员点击明确的确认按钮后执行网站写入。
  async function confirm() {
    if (!draft || !onConfirmDraft || busy) return;
    setBusy(true);
    setError("");
    setDraft(undefined);
    try {
      await onConfirmDraft(draft);
      if (!isCurrent()) return;
      setNotice(`已创建${draft.kind === "movie" ? "电影" : "剧集"}草稿《${draft.name}》。`);
    } catch (cause) {
      showError(normalizeError(cause as CaughtValue), "无法确认草稿是否创建成功，请在内容管理中检查。");
    } finally { if (isCurrent()) setBusy(false); }
  }

  return <>
    <p className="mh-agent-disclosure">需要模型解析时，本轮消息和必要的结构化筛选条件会发给 DeepSeek。片单和数量由本站生成。对话保存在你的账号，管理员可以查看。</p>
    {role === "admin" && <p className="mh-agent-disclosure">从后台打开私密影片时，请先在公开站登录普通账号。</p>}
    <div className="mh-agent-history" ref={scroll} role="log" aria-label="对话">
      {next && <Button type="button" disabled={busy} onClick={() => { void loadOlder(); }}>更早的对话</Button>}
      {historyState === "ready" && turns.length === 0 && !search && <p>可以问我「片库里有哪些影片？」</p>}
      {turns.slice().reverse().map((turn) => <article key={turn.id} className="mh-agent-turn" ref={turn === turns[0] ? latestTurn : undefined}>
        <p className="mh-agent-question"><strong>你</strong><span>{turn.prompt}</span></p>
        <p><strong>影片助手</strong><span>{turn.reply}</span></p>
        {turn.search && turn.search.turn_id !== search?.turn_id && !invalidAnchors.includes(turn.search.turn_id)
          && <AgentSearchResults result={turn.search} />}
      </article>)}
      {search && <div ref={currentResults}><AgentSearchResults result={search} current /></div>}
    </div>
    {draft && <section className="mh-agent-action">
      <p>新建{draft.kind === "movie" ? "电影" : "剧集"}草稿《{draft.name}》</p>
      <Button type="button" disabled={busy} onClick={() => { void confirm(); }}>确认创建草稿</Button>
      <Button type="button" disabled={busy} onClick={() => setDraft(undefined)}>取消</Button>
    </section>}
    {notice && <p role="status">{notice}</p>}
    {searchNotice && <p role="status">{searchNotice}</p>}
    {(busy || historyState === "loading") && <p role="status">{historyState === "loading" ? "正在载入对话…" : "正在处理…"}</p>}
    {historyState === "error" && <div className="mh-agent-action">
      <p role="alert">未能加载对话，请重试。</p>
      <Button type="button" onClick={() => {
        // 保留标签页引用，重新验证同一个查询后才恢复发送。
        setHistoryState("loading");
        setHistoryAttempt((attempt) => attempt + 1);
      }}>重试加载对话</Button>
    </div>}
    {error && <p role="alert">{error}</p>}
    <form className="mh-agent-form" onSubmit={(event) => { void send(event); }}>
      <Field label="消息"><textarea rows={2} maxLength={2000} value={input} disabled={busy || historyState !== "ready"}
        onChange={(event) => setInput(event.target.value)} /></Field>
      <Button variant="primary" type="submit" disabled={busy || historyState !== "ready" || !input.trim()}>发送</Button>
    </form>
  </>;
}
