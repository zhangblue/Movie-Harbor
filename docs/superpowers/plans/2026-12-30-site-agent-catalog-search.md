# 影片助手第一版增强实现计划

> **面向 AI 代理的工作者：** 使用 subagent-driven-development 或 executing-plans 逐任务实现，并用复选框跟踪进度。开始实现前阅读本文、对应规格和根 AGENTS.md 指定的主设计、主计划与直接相关的增量文档。

**目标：** 登录用户可以在影片助手中组合找片条件、连续追问，并从结果卡进入已有播放器。

**架构：** 模型解析受限动作，助手保存账号隔离的搜索轮次，目录后端负责查询与播放资格。管理员和普通用户复用现有浮窗、接口和播放器授权规则。

**技术栈：** Rust、Axum、SeaORM、PostgreSQL、React、TypeScript、Vitest、Playwright。

**规格：** [影片助手第一版增强设计](../specs/2026-12-30-site-agent-catalog-search-design.md)

## 文件边界

| 位置 | 职责 |
| --- | --- |
| `backend/src/catalog/{mod,query,agent_search}.rs` | 扩展共享发布候选查询，负责助手筛选、计数、分页和有序批量回读。 |
| `backend/src/site_agent/{search,search_history,deepseek}.rs`、`backend/src/site_agent.rs` | 搜索动作、轮次存储、聊天和个人历史接线、模型输入边界。 |
| `backend/src/entities/agent_turn.rs`、`backend/migration/src/lib.rs` 及新增迁移 | 给现有轮次增加可空版本化搜索快照。 |
| `frontend/packages/api-client/src/{agent,types}.ts` | 扩展聊天和历史接口类型。 |
| `frontend/packages/ui/src/AgentLauncher.tsx`、`frontend/packages/ui/src/AgentSearchResults.tsx`、`frontend/packages/ui/src/agentSearchAnchor.ts` | 浮窗卡片、站内链接和标签页锚点。 |
| `backend/tests/{catalog_test,site_agent_database_test,site_agent_test}.rs`、`backend/src/site_agent/tests.rs` | 目录、账号隔离、模型传输和旧行为回归。 |
| `tests/e2e/site-agent-search.spec.ts`、`docs/guides/deployment.md` | 隔离流程验收和用户说明。 |

## 全局约束

- 按任务顺序先写失败测试，再实现最少变更。新增或修改的函数、类型、测试与关键调用点遵循项目中文注释约定。
- 默认每批 5 条，用户指定 1–10 条按请求执行，超过 10 条上限为 10 并提示可继续翻页。公开浏览保留现有每页 20 条及筛选语义。
- 保留管理员确认创建草稿、按名查草稿、账户历史与审阅行为。影片卡片只取有效发布且可播放的内容，并沿用播放及媒体鉴权。
- 搜索结果、私密片单和精确统计保存在本地。出站模型上下文只使用当前用户输入和获准的结构化字段。
- 实现从独立功能分支开始，沿用项目测试与 PR 流程。仅在获授权范围内提交、推送和合并。

## 审查重点

- 被归档的第二张历史卡不能被后面的卡替代，也不能继续暴露名称或播放链接。任务 2。
- 提交其他身份的轮次 ID 或在另一个标签页发起新查询，不能改变当前追问的指向。任务 2、3。
- 精确数量、查询命中的私密名称和旧助手回复不能进入第二次模型请求。任务 2。
- 剧集第一条记录是草稿或缺视频时，播放目标应选择下一条有效已发布单集；完全缺少有效视频的内容在计数前排除。任务 1。
- 登出时在途的聊天或历史响应不能把上一账号的卡片带回浮窗，存储不可用时当前页面仍可追问。任务 3。

## 任务 1：可播放的目录筛选和批量投影

- [ ] 在 `backend/tests/catalog_test.rs` 增加真实 PostgreSQL 用例。覆盖 120 分钟上、下边界及缺失时长，2020 年含或不含边界，多题材任一与全部、同名保留、仅公开与仅私密、同排序键下的连续两批，以及影视缺视频和首个有效单集。断言返回总数与可播放候选一致，公开目录已有测试继续通过。
- [ ] 在隔离 PostgreSQL 上运行 `cargo test -p movie-harbor-api --test catalog_test`，确认新增用例因助手查询能力缺失而失败。
- [ ] 在 `backend/src/catalog/agent_search.rs` 定义 `AgentCatalogFilter`、`AgentCatalogPage`、`AgentContentRef` 和 `AgentCatalogCard`。提供 `search(db, filter, include_private)` 和 `rehydrate(db, refs, include_private)`。前者在同一只读快照计数、分页和投影，后者批量按最新可见性和播放资格解析，并按输入顺序返回可空条目。复用 `query.rs` 的发布候选、匹配、排序和题材投影；在候选层应用年份、时长、访问范围、题材及可播放资格。电影使用影片 ID，剧集批量选择按季序号、集序号、ID 排序的首条有效可播放单集。用同一资格规则支撑查询和回读。
- [ ] 重新运行目录测试，检查真实数据库查询中总数与当前批一致。以实际查询计划决定是否需要索引。

## 任务 2：搜索动作、轮次恢复和权限校验

- [ ] 扩展 `backend/tests/site_agent_database_test.rs` 和 `backend/tests/site_agent_test.rs`，验证管理员与普通用户分离、同名账号隔离、无锚点、无效和跨账号锚点同形提示、旧请求和旧历史、空结果改条件、查询后归档第二项保留空位、首条剧集单集失效后重新定位。两个锚点交叉发请求，分别断言原序号。覆盖个人响应的缓存头。
- [ ] 在 `backend/src/site_agent/tests.rs` 用现有模型替身验证类型受限动作、默认及最大批大小、隐含电影类型在删除时长后的恢复、追问字段合并、超时保留锚点和缺模型仍可翻页或查序号。断言伪造字段、SQL、内容 ID、无效范围和未知题材不能执行；捕获模拟请求，断言私密片名、精确总数和旧正文从未出站，同时回归管理员草稿提议和本地私密片单。
- [ ] 运行 `cargo test -p movie-harbor-api --test site_agent_test --test site_agent_database_test` 和 `cargo test -p movie-harbor-api --lib site_agent::tests`，确认新增行为断言先失败。
- [ ] 增加可空 JSONB 快照迁移，注册到当前迁移序列尾部，更新 `agent_turn` 实体。定义 `SearchSnapshotV1` 保存规范条件、页及批大小、有序内容标识和快照总数；不理解的格式版本或形状异常视为无效锚点。新增真实 PostgreSQL 测试验证可保留升级前历史、迁移可按项目约定回滚，以及正常账号所有权约束继续有效。
- [ ] 在 `search.rs` 实现 `SearchAction` 和可校验的字段级补丁（保留、清除、设置）。校验请求后以账号和轮次查锚点，按本地动作优先、模型解析其次的顺序执行。只有成功查出新的批次（包括空首批）才推进锚点；详情、末批、澄清和失败继续沿用原锚点。明确序号用一基索引读取原 ID，并回查权限。转换模型返回的查询动作之前，先关闭片名列表外发路径，改为本地查询及计数。
- [ ] 在 `search_history.rs` 解析可选字符串 `search_turn_id`，实现聊天 `search`、历史项 `search`、首次历史 `active_search`，与通用文本一起保存和读取。历史恢复用任务 1 的批量回读；缺项用占位并隐藏快照总数。请求没提供锚点时允许独立搜索，首次读历史才择账号最新锚点；显式无效锚点不自动切换。持久化失败不向客户端返回成功。
- [ ] 重跑本任务测试及任务 1 目录回归。用真实 PostgreSQL 验证迁移与账户隔离。

## 任务 3：浮窗卡片、播放链接和标签页锚点

- [ ] 在共享 UI 和现有 `frontend/admin-web/src/agent/AgentPage.test.tsx` 添加用例，断言卡片含详情链接、电影和剧集播放链接、无海报占位与不可播放历史占位。用 API mock 覆盖首次恢复、连续传递锚点、跨标签同账号隔离、移动窄宽度与键盘访问、加载保留结果、重试、登出及迟到响应丢弃。新增 API client 测试，断言仅在提供时发送 `search_turn_id`。
- [ ] 运行 `npm test --workspaces`，确认新增断言因缺少搜索结果和锚点接口失败。
- [ ] 在 API 客户端新增 `AgentSearchResult`、`AgentSearchCard` 和带类型区分的播放目标。扩展 `AgentReply`、`AgentTurn` 和 `AgentHistory` 的可选字段；保留 `chatWithAgent` 和 `listAgentHistory` 的旧参数用法。
- [ ] 在共享 UI 实现 `AgentSearchResults`，使用类型化 ID 构造网站根路径详情和播放器链接，兼容前台与后台部署路径。浮窗按身份及请求世代维护当前查询；`agentSearchAnchor.ts` 在标签页会话存储里仅记录当前锚点字符串，刷新后交给后端复核。注销、身份更换或失效时清理旧结果，存储不可用时使用组件状态。
- [ ] 重跑 `npm test --workspaces` 和 `npm run build --workspaces`，确认两个入口共享卡片、管理员审阅与草稿确认仍可用。

## 任务 4：隔离端到端验收和文档

- [ ] 在 `tests/e2e/site-agent-search.spec.ts` 添加隔离片库场景，使用明确的固定输入和固定模型动作。真实后端的模型动作及隐私出站在任务 2 用模拟上游完成集成测试；Playwright 可拦截明确限定的模型依赖聊天请求以注入任务 2 锁定的契约数据，同时让播放路由和媒体鉴权走真实站点。另用真实聊天接口验证无锚点本地追问及无需模型的私密片单。禁止引入生产可配置的模拟模型端点。
- [ ] 运行 `npm run test:e2e` 确认测试基线能复现要防的失败；按需补齐夹具，验证找三部、加年份、问第二部、点播、刷新及恢复，覆盖有效剧集首集和普通账号下私密影片重新鉴权。报告区分浏览器契约替身和真实后端测试范围。
- [ ] 更新 `docs/guides/deployment.md`，说明自然语言示例、时长取自入库值、剧集起播、管理员聊天导航及本地计数的数据边界。删除旧文档中把私密片名名单和计数交给模型的说明。
- [ ] 按根 AGENTS.md 执行 Rust 格式和 Clippy、真实 PostgreSQL 相关测试、前端 workspace 检查、隔离 E2E、`node --test tests/documentation.test.mjs` 与 `git diff --check`。只有读到对应成功输出后才报告通过。
