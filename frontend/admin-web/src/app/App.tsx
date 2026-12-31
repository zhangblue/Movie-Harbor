import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, clearCsrfToken, getSession, logout } from "@movie-harbor/api-client";
import { Button, clearAgentSearchAnchor, Field } from "@movie-harbor/ui";
import { LoginPage } from "../auth/LoginPage";
import { AccountMenu } from "../auth/AccountMenu";
import { ChangePasswordDialog } from "../auth/ChangePasswordDialog";
import { ContentPage, initialContentListState } from "../content/ContentPage";
import { MovieEditor } from "../movies/MovieEditor";
import { SeriesEditor } from "../series/SeriesEditor";
import { GenrePage } from "../genres/GenrePage";
import { AgentAuditPage } from "../agent/AgentAuditPage";
import { AgentPage } from "../agent/AgentPage";
import { UserPage } from "../users/UserPage";
import { SystemOverviewPage } from "../system/SystemOverviewPage";
import { useMounted } from "./useMounted";
import "@movie-harbor/ui/theme.css";
import "../styles.css";

// 描述认证加载、匿名、错误和已认证状态，在应用切换页面时使用。
type Auth = { state: "loading" } | { state: "anonymous" } | { state: "error" } | { state: "authenticated"; name: string };
// 协调认证及后台页面导航，在管理后台启动时渲染。
export function App() {
  const [auth, setAuth] = useState<Auth>({ state: "loading" });
  const [attempt, setAttempt] = useState(0);
  const [notice, setNotice] = useState("");
  const [passwordOpen, setPasswordOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [deletionNotice, setDeletionNotice] = useState<{ message: string; warning: boolean } | null>(null);
  const [section, setSection] = useState("内容管理");
  const [moviePage, setMoviePage] = useState<{ id: string | null; deleting: boolean } | null>(null);
  const [seriesPage, setSeriesPage] = useState<{ id: string | null; deleting: boolean } | null>(null);
  const [creating, setCreating] = useState(false);
  const [contentList, setContentList] = useState(initialContentListState);
  const mounted = useMounted();
  const assistantSession = useRef<{ name?: string; generation: number }>({ generation: 0 });

  // 认证成功后记录管理员身份；恢复到不同账号时撤销旧助手引用。
  const acceptAdmin = useCallback((name: string) => {
    const previous = assistantSession.current;
    if (previous.name !== name) {
      clearAgentSearchAnchor("admin", previous.name);
      assistantSession.current = { name, generation: previous.generation + 1 };
    }
    setAuth({ state: "authenticated", name });
  }, []);

  // 会话失效或退出成功时清除令牌与后台导航状态，再回到登录页并显示相应提示。
  const expire = useCallback((message = "会话已失效，请重新登录。") => {
    const previous = assistantSession.current;
    clearAgentSearchAnchor("admin", previous.name);
    assistantSession.current = { generation: previous.generation + 1 };
    clearCsrfToken();
    setAuth({ state: "anonymous" });
    setPasswordOpen(false);
    setMoviePage(null);
    setSeriesPage(null);
    setCreating(false);
    setSection("内容管理");
    setNotice(message);
  }, []);
  // 子页面收到会话失效通知时复用统一清理，避免保留已认证界面。
  const onExpired = useCallback(() => expire(), [expire]);

  // 启动或用户重试时确认会话；401 返回登录，网络等其他失败显示重试界面。
  useEffect(() => {
    let ignore = false;
    setAuth({ state: "loading" });
    // 延迟到微任务后请求，跳过严格模式中已清理的首次执行，避免多余共享会话请求。
    void Promise.resolve().then(async () => {
      if (ignore) return;
      try {
        const session = await getSession();
        if (!ignore) acceptAdmin(session.name);
      } catch (cause) {
        if (ignore) return;
        if (cause instanceof ApiError && cause.status === 401) expire("");
        else setAuth({ state: "error" });
      }
    });
    // 卸载或重试时丢弃旧响应，防止过期请求覆盖当前认证状态。
    return () => { ignore = true; };
  }, [attempt, acceptAdmin, expire]);

  // 撤销管理员会话并处理恢复，在点击退出登录时调用。
  async function signOut() {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await logout();
      if (mounted.current) expire("已退出登录。");
    } catch (cause) {
      if (!mounted.current) return;
      if (cause instanceof ApiError && cause.status === 401) expire();
      else {
        // 退出即使网络失败也会清除本地令牌，重新读取会话可恢复令牌并判断退出是否已生效。
        try {
          const session = await getSession();
          // 会话仍有效时保留后台并提示用户重试；如果恢复到其他账号则切换助手身份。
          if (mounted.current) {
            acceptAdmin(session.name);
            setError("退出登录失败，请重试。");
          }
        } catch (sessionError) {
          if (mounted.current) {
            // 会话已撤销则按成功退出处理；无法确认时进入会话重试页。
            if (sessionError instanceof ApiError && sessionError.status === 401) expire("已退出登录。");
            else { setAuth({ state: "error" }); setPasswordOpen(false); }
          }
        }
      }
    } finally { if (mounted.current) setBusy(false); }
  }

  if (auth.state === "loading") return <main className="session-state"><p role="status">正在确认管理员会话…</p></main>;
  if (auth.state === "error") return <main className="session-state"><p role="alert">无法确认管理员会话，请检查网络后重试。</p><Button onClick={() => setAttempt(attempt + 1)}>重试</Button></main>;
  if (auth.state === "anonymous") return <LoginPage notice={notice} onLogin={(name) => { /* 登录成功后清除旧错误并进入已认证后台。 */ setError(""); acceptAdmin(name); }} />;
  const generation = assistantSession.current.generation;
  // 助手在历史、搜索与草稿确认返回时校验原管理会话仍然有效。
  const isAssistantSessionCurrent = () => mounted.current && assistantSession.current.generation === generation;
  return <>
    <div className="admin-shell" inert={passwordOpen || busy}>
      <header className="admin-header"><a href="/" className="brand"><span className="brand-mark" aria-hidden="true">M</span>Movie Harbor<span className="admin-label">管理后台</span></a>
        <div className="admin-header-actions">
          <AgentPage accountName={auth.name} sessionKey={generation} isSessionCurrent={isAssistantSessionCurrent}
            onExpired={onExpired} onCreated={() => {
            // 草稿创建成功后使内容管理列表重新读取。
            setContentList((value) => ({ ...value, revision: value.revision + 1 }));
          }} />
          <AccountMenu name={auth.name} onPassword={() => setPasswordOpen(true)} onLogout={() => { void signOut(); }} disabled={busy} />
        </div>
      </header>
      <div className="admin-layout"><nav className="sidebar" aria-label="后台导航"><p className="eyebrow">工作台</p>
        {["内容管理", "用户管理", "题材配置", "助手对话记录", "系统设置"].map((label) => <button key={label} type="button" className="side-link" aria-current={section === label ? "page" : undefined} onClick={() => setSection(label)}>{label}</button>)}
      </nav><main className="admin-content">
        {error && <p role="alert" className="error-message">{error}</p>}
        {deletionNotice && <p role={deletionNotice.warning ? "alert" : "status"} className={deletionNotice.warning ? "error-message" : undefined}>{deletionNotice.message}</p>}
        {section === "内容管理" && creating && <Field label="新建内容形态" className="movie-field-short"><select value={seriesPage ? "series" : "movie"} onChange={(event) => {
          // 切换新建形态时关闭另一编辑器，避免两套未保存表单同时保留。
          if (event.target.value === "series") { setMoviePage(null); setSeriesPage({ id: null, deleting: false }); }
          else { setSeriesPage(null); setMoviePage({ id: null, deleting: false }); }
        }}><option value="movie">电影</option><option value="series">剧集</option></select></Field>}
        {section === "内容管理" ? seriesPage ? <SeriesEditor seriesId={seriesPage.id} initialDelete={seriesPage.deleting} resumeCreation={creating} onCreated={(id) => setSeriesPage({ id, deleting: false })} onDeleteSuccess={() => { /* 删除已完成时显示成功提示并使列表重新读取当前页。 */ setDeletionNotice({ message: "内容及其媒体文件已删除", warning: false }); setContentList((value) => ({ ...value, revision: value.revision + 1 })); }} onDeleteFinalization={() => { /* 数据已删除但物理收尾失败时仍刷新列表，并提示管理员检查恢复结果。 */ setDeletionNotice({ message: "内容已删除，但媒体文件清理未完成。请检查媒体目录权限并重启服务，系统将在启动时继续恢复。", warning: true }); setContentList((value) => ({ ...value, revision: value.revision + 1 })); }} onBack={() => { /* 离开整剧编辑器时结束新建流程，恢复内容列表。 */ setSeriesPage(null); setCreating(false); }} onExpired={onExpired} /> : moviePage ? <MovieEditor key={moviePage.id ?? "new"} movieId={moviePage.id} initialDelete={moviePage.deleting} onDeleteSuccess={() => { /* 删除已完成时显示成功提示并使列表重新读取当前页。 */ setDeletionNotice({ message: "内容及其媒体文件已删除", warning: false }); setContentList((value) => ({ ...value, revision: value.revision + 1 })); }} onDeleteFinalization={() => { /* 数据已删除但物理收尾失败时仍刷新列表，并提示管理员检查恢复结果。 */ setDeletionNotice({ message: "内容已删除，但媒体文件清理未完成。请检查媒体目录权限并重启服务，系统将在启动时继续恢复。", warning: true }); setContentList((value) => ({ ...value, revision: value.revision + 1 })); }} onBack={() => { /* 离开电影编辑器时结束新建流程，恢复内容列表。 */ setMoviePage(null); setCreating(false); }} onExpired={onExpired} /> : <ContentPage state={contentList} setState={setContentList} onExpired={onExpired} onOpen={(row, action) => {
          // 新建从电影草稿开始；已有记录按内容形态及删除意图选择对应编辑器。
          if (!row) { setCreating(true); setMoviePage({ id: null, deleting: false }); return; }
          setCreating(false);
          if (row.kind === "movie") setMoviePage({ id: row.id, deleting: action === "delete" });
          else setSeriesPage({ id: row.id, deleting: action === "delete" });
        }} /> : section === "用户管理" ? <UserPage onExpired={onExpired} /> : section === "题材配置" ? <GenrePage onExpired={onExpired} /> : section === "助手对话记录" ? <AgentAuditPage onExpired={onExpired} /> : <SystemOverviewPage onExpired={onExpired} />}
      </main></div>
    </div>
    {busy && <p className="session-state" role="status">正在退出登录…</p>}
    {passwordOpen && <ChangePasswordDialog onClose={() => setPasswordOpen(false)} onChanged={() => expire("密码已修改，请重新登录。")} onExpired={onExpired} />}
  </>;
}
