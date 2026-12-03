# 普通用户观看历史实现计划

> **面向 AI 代理的工作者** 使用 subagent-driven-development 或 executing-plans 逐任务实现。用复选框跟踪进度。

**目标** 普通用户按最近观看顺序查看未播完的电影和单集，并从已同步的位置续播。

**架构** 在现有进度模块增加会话隔离的历史查询，公开站消费分页数据，并走现有播放器续播入口。

**技术栈** Rust、Axum、SeaORM、PostgreSQL、React、TypeScript。

**规格** [普通用户观看历史设计](../specs/2026-12-03-viewer-watch-history-design.md)

## 文件职责

- `backend/src/viewer_progress/dto.rs`、`routes.rs` 定义历史契约并注册认证路由。
- `backend/src/viewer_progress/history.rs` 提供按账号筛选及分页查询。核对 `service.rs` 的可播放条件和墓碑语义。
- `backend/tests/viewer_progress_test.rs` 验证数据库查询和认证行为。
- `frontend/packages/api-client/src/{types,public,index}.ts` 暴露只读历史接口，`public.test.ts` 验证请求。
- `frontend/public-web/src/history/{HistoryPage,HistoryPage.test}.tsx` 实现最近观看网格、进度展示和续播交互。
- `frontend/public-web/src/app/App.tsx` 接入账号入口、路由与身份失效。复用 `player/progressStore.ts` 合并规则，必要时在其中提取单条合并入口。
- `tests/e2e/playback.spec.ts` 验证独立会话续播。同步更新 `README.md` 的进度和观看历史说明。

## 全局约束与审查重点

沿用规格中的 20 条分页、最近观看优先、同视频去重和未完成最多 99%。新代码及测试维护中文注释。

- 旧账号迟到响应由页面丢弃，退出后显示登入提示，由任务 2 覆盖。
- 不可播放目标和移除墓碑在分页前过滤，由任务 1 覆盖。
- 不同日期的记录共用一个网格，跨页合并时按最近观看排序并去重，由任务 2 覆盖。
- 点击时复核其他设备的更新、完成或移除，并保留较新的有效本地进度，由任务 2 覆盖。
- 独立设备无预置本地缓存也能恢复指定单集和时间，由任务 3 覆盖。

### 任务 1：完整的历史读取接口

- [ ] 在 `viewer_progress_test.rs` 增加 `history_returns_only_current_viewers_resumable_records` 和 `history_paginates_after_visibility_filters`。断言匿名及仅持管理员 Cookie 为 401、无效页码为 400、有效超页为空、响应不可缓存。以两个普通用户、已归档父剧、无媒体目标、已完成记录和新于进度的单集及整剧墓碑验证过滤。准备超过 20 个有效条目，校验同时间稳定顺序和总数。
- [ ] 用项目测试库执行 `cargo test --workspace --test viewer_progress_test history_`，确认新测试因缺少历史接口失败。
- [ ] 注册 `GET /api/viewer/history`，复用普通用户认证中间件。实现 `history::list(db: &DatabaseConnection, viewer_id: Uuid, page: u64) -> Result<HistoryPage, ServiceError>`，验证页码和偏移量，批量连接电影、单集、季和剧集。使用同一可重复读快照计算过滤后的总数与列表，响应加 `private, no-store`。所有写入及冲突合并继续走原同步接口。
- [ ] 重跑历史和原有进度测试，记录实际 PostgreSQL 的通过结果。
- [ ] 在功能分支提交接口及测试。

### 任务 2：账号入口、观看列表和续播

- [ ] 在 `public.test.ts` 增加历史请求测试，断言使用 `/api/viewer/history?page=2`。页面测试覆盖单一网格、最近观看优先、跨页去重、99.9% 显示 99%、不足 1% 的文案、历史失败重试、旧身份迟到、指定单集和本地较新进度。模拟点击前另一设备推进、完成和移除，断言只使用有效进度续播，完成或移除时刷新并保留在历史页。
- [ ] 执行 `npm test --workspace @movie-harbor/api-client` 和 `npm test --workspace @movie-harbor/public-web`，确认新增用例因目标功能缺失失败。
- [ ] 定义判别联合类型 `ViewerHistoryItem` 和 `ViewerHistoryPage`，实现 `listViewerHistory(page: number, viewerId: string): Promise<ViewerHistoryPage>`。从账号区接入 `/history`，登录会话确认后渲染历史页，以身份代次隔离读取和重试。使用首页网格和共用海报组件，海报右下角显示「已观看 N%」，页面标题右侧显示返回首页链接。按 `kind + id` 合并追加结果，以最近保存时间排序。选择条目时重读现有进度快照，按规格校验可续播并回填当前账号缓存，随后导航到电影或明确指定单集的 `resume=1` 路由。
- [ ] 重跑两个 workspace 的测试并执行 `npm run build --workspace @movie-harbor/public-web`。
- [ ] 在功能分支提交公开站与 API 客户端变更。

海报左下角显示设备本地日期，使用完整的观看时间决定排列顺序。海报右上角显示与首页相同的私密标记，右下角显示进度。片名查询由历史接口在分页前处理，页面从第一页显示匹配记录。浏览器测试核对窄屏下的标记位置、查询与单集续播。

### 任务 3：跨设备端到端验收

- [ ] 在 `tests/e2e/playback.spec.ts` 补充真实浏览器场景。两个独立上下文登录同一普通账号，设备 A 写入不同日期的进度，其中至少一条由播放器产生。确认设备 B 在同一个网格中看到按最近观看排序的海报和「已观看」百分比，点击单集后校验播放地址和实际恢复的位置。完成后刷新历史，验证该条消失。
- [ ] 更新 README，说明跨设备同步及观看历史入口。执行 `node --test tests/documentation.test.mjs`，核对规格链接可解析。
- [ ] 执行 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、相关 PostgreSQL 测试、受影响前端测试与构建、`npm run test:e2e` 和 `git diff --check`。
- [ ] 在功能分支提交验收与说明，逐项记录实测结果。
