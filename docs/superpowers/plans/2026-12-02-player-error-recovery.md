# 播放器错误提示与恢复实现计划

> 面向实现者：使用 executing-plans 在当前会话按任务执行，先写失败测试，再实现并验证。

**目标：** 电影和单集播放失败时用中文说明原因，并允许保留位置手动恢复。

**架构：** 专用媒体诊断模块执行受限 HEAD 与中文错误分类，播放器恢复 Hook 管理异步代次、缓冲与重载；现有 VideoPlayer 继续拥有进度保存与续播选择。

**技术栈：** 现有 React 19、TypeScript、Vitest、Playwright，不增加依赖。

**规格：** `docs/superpowers/specs/2026-12-02-player-error-recovery-design.md`。

## 全局约束与审查重点

- 错误与操作均使用中文，不展示底层异常；404 不区分不存在和无权访问。
- 只探测同源 `/media/`，HEAD 不读取正文，5 秒超时；切换内容和身份后取消旧结果。
- 缓冲提示延迟 800 毫秒，持续 15 秒提供重载；禁止自动重试或自动恢复声音。
- 重载产生的归零与暂停不能覆盖有效进度，未确认续播和已完成状态必须保留。
- 错误期间重复点击、迟到 HEAD、元数据晚到和 StrictMode 清理不能串扰当前播放器。
- 命名函数、类型、测试和关键调用点补充中文注释，保留既有权限与进度同步边界。

## 任务 1：受限诊断与中文原因

文件：新增 `frontend/public-web/src/player/playbackFailure.ts`、`playbackFailure.test.ts`。

- [x] 编写失败测试：HEAD 200/206、404、401/403、5xx、超时、取消、离线、网络与解码分类；拒绝跨站/非媒体 URL，不读取正文。
- [x] 运行 `npm test --workspace @movie-harbor/public-web -- src/player/playbackFailure.test.ts`，确认因模块不存在而失败。
- [x] 实现 `inspectPlaybackSource(src, signal): Promise<PlaybackFailure | null>` 与 `describeMediaFailure(code, offline): PlaybackFailure`，返回固定中文文案与错误类别。
- [x] 重跑聚焦测试，全部通过后进入任务 2。

## 任务 2：缓冲、重载与进度保护

文件：新增 `frontend/public-web/src/player/usePlaybackRecovery.ts`、`VideoPlayer.test.tsx`；修改 `VideoPlayer.tsx`、`PlayerPage.test.tsx`、`styles.css`。

- [x] 先写失败测试：错误原因可见；短暂缓冲不闪烁，15 秒可重载；一次诊断与重复重试保护；过期身份停止恢复；手动重载恢复位置并等待点击播放；暂停归零不覆盖旧进度；续播选择与完成状态保留；切集/换账号/卸载取消旧探测。
- [x] 实现 Hook 的判别状态、取消和计时器，播放器事件接入诊断并用恢复锁保护进度；必要时从现有存储获取同一内容的最后有效位置，禁止跨账号读取。
- [x] 运行公开站全量测试与构建，处理既有播放器提示断言的变更。

## 任务 3：浏览器验收与文档

文件：修改 `tests/e2e/playback.spec.ts`、`docs/guides/development.md`。

- [x] 先新增真实浏览器中视频请求暂时失败、显示中文原因、恢复请求并手动重载后可播放的测试，以及不可访问媒体安全提示。
- [x] 执行隔离 `npm run test:e2e`，覆盖既有电影、单集、Range、权限和重启持久化。
- [x] 补充播放器测试说明，执行文档契约与 `git diff --check`，记录真实验证结果。
- [x] 按规格审查全部改动；无提交/发布新指令时交付可审查的本地功能分支。
