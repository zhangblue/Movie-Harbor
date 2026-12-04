# WebVTT 字幕与管理员下载实现计划

> **面向 AI 代理的工作者：** 使用 subagent-driven-development 或 executing-plans 逐任务实现。先运行失败测试，再编写对应实现。

**目标：** 管理员通过后台或 MCP 为草稿电影和单集上传可选字幕。浏览器默认显示已授权字幕，管理员可按影片或单集下载媒体。

**架构：** 字幕复用现有媒体资产、独占槽位、附件事务和受控文件服务。后台与 MCP 共享版本化上传 API，公开站在原有视频元素上绑定原生字幕轨。

**技术栈：** Rust、Axum、SeaORM、PostgreSQL、Caddy、React、TypeScript、现有 MCP TypeScript 服务。

**规格：** [影片字幕与管理员下载设计](../specs/2026-12-04-webvtt-subtitles-and-admin-download-design.md)

## 全局约束

- 管理端电影和单集详情分别新增可空 `subtitle`，沿用现有媒体元数据字段。公开电影和单集返回可空 `subtitle_url`，其余公开响应不增加内部字段。
- 文件限制为 UTF-8 WebVTT（`.vtt`），最多 5 MiB。规范存储键为 `subtitle/<两位十六进制>/<无连字符 UUID>.vtt`，规范媒体类型为 `text/vtt`。
- 两条字幕写入口是 `/api/admin/media/movies/{id}/subtitle?version=n` 与 `/api/admin/media/episodes/{id}/subtitle?version=n&series_version=m`。POST 接受一个 Multipart `file`，返回现有上传资产响应。DELETE 返回更新后的 `version` 以及适用的 `series_version`。单集操作按现有顺序锁定父剧集和单集，并推进两个版本。
- 下载链接为 `/media/download/<storage_key>`，仅允许有归属的视频和字幕。Caddy 先授权，再使用同一文件服务提供 GET、HEAD 和 Range。
- 播放入口、草稿状态机、剧集层级、现有 API/导入客户端和 Cookie 权限保持兼容。为全部新增或修改的声明和关键调用点维护中文注释。

## 审查重点

- 已发布剧集下的草稿单集可以上传，已发布或归档的单集本身不能修改，过期父版本不能覆盖较新的编辑。
- 删除季或剧集时，字幕计入删除预览且随其他媒体同步回收。替换时若事务尚未提交，旧文件和旧关联仍可恢复。
- 同一资产不能绑定两个槽位，旧库升级后已有视频和内容状态保持有效。回退遇到现存字幕资产时拒绝执行。
- 私密单集字幕在退出普通用户会话后立刻不可访问。普通用户不能获取管理员下载地址的附件响应，公开播放地址仍按原有规则授权。
- 视频保存成功但字幕校验失败时，后台显示实际保存结果，保留字幕以便重试。切集不会复用上一集的字幕，字幕加载不触发历史续播自动播放。

---

### 任务 1：字幕存储、事务及内容清理

**文件：** `backend/migration/src/lib.rs`、新增 `m20261204_000011_webvtt_subtitles.rs`、`backend/src/entities/{movie,episode}.rs`、`backend/src/media/{mod,path,storage,validation,upload,routes,removal}.rs`、`backend/src/{movies,series}/{dto,service}.rs`。测试在 `backend/tests/{migration_test,media_upload_test,media_removal_test}.rs`。

- [x] 先写迁移契约，断言版本 10 已有电影和单集升级后字幕槽位为 NULL，插入字幕后独占归属有效，复用同资产失败，有资产时拒绝回退。运行 `cargo test --manifest-path backend/Cargo.toml --test migration_test`，预期新列尚不存在。
- [x] 先写上传与清理测试，断言有效 VTT 成功、SRT 和非法 UTF-8 或格式被拒绝、超过 5 MiB 返回 413、版本冲突不改关联、电影和单集替换后旧文件消失、失败时旧绑定仍在、删除字幕和删除季或剧集会同步删除字幕。运行 `cargo test --manifest-path backend/Cargo.toml --test media_upload_test --test media_removal_test`，预期新路由不存在。
- [x] 实现迁移，增加可空外键、扩展用途与槽位约束，更新电影和单集独占归属触发器，并使空字幕的回退保留旧有绑定。实现流式暂存与 VTT 校验，在上传限制内验证 UTF-8、可选 BOM、WEBVTT 头与至少一个有效时间提示，识别常用 NOTE、STYLE 和 REGION 块。
- [x] 将字幕加入附件目标、版本预检、替换和删除协议。扩展电影和单集管理 DTO 及删除影响统计。确认锁顺序与现有单集行为一致，复用持久清理清单和启动恢复。
- [x] 使用真实 PostgreSQL 重跑本任务测试，读取输出确认失败场景和迁移均通过。

### 任务 2：受控字幕读取、公开详情及管理员下载

**文件：** `backend/src/media/authorization.rs`、`backend/src/catalog/{dto,query}.rs`、`Caddyfile`、`backend/tests/{media_authorization_test,catalog_test}.rs`。

- [x] 先写授权矩阵，断言公开字幕允许匿名、私密字幕需要普通用户会话、草稿和归档只允许管理员，所有管理员下载地址对非管理员返回 404，无归属资产拒绝，并断言下载授权响应带安全文件名。先写目录测试，断言电影和单集返回对应的 `subtitle_url`，未上传时为 NULL。运行 `cargo test --manifest-path backend/Cargo.toml --test media_authorization_test --test catalog_test`，预期新授权或 DTO 断言失败。
- [x] 在现有归属查询加电影和单集字幕槽，继承各自视频的生命周期判定。管理员下载分支在验证代理和归属后只承认管理员会话，用受限 ASCII 后备文件名和标准编码的 UTF-8 原名生成 Content-Disposition。
- [x] 在 Caddy 的下载处理链先清除外来内部下载头，再授权、设置附件响应头和静态文件映射。授权使用原始下载 URI，静态服务只接收映射后的受控存储键。通过现有 no-store 和 nosniff 策略服务 VTT 和下载请求。
- [x] 用同一 PostgreSQL 测试环境重跑授权矩阵、目录测试，确认权限回归测试全部通过。跨服务 Range 和响应头在任务 5 验证。

### 任务 3：管理后台和原生字幕轨

**文件：** `frontend/packages/api-client/src/{admin,dataTypes,types}.ts`、`frontend/admin-web/src/movies/{MovieEditor,VideoPicker,SubtitlePicker}.tsx`、`frontend/admin-web/src/series/{EpisodeRow,SeriesEditor}.tsx` 及其现有动作模块、`frontend/public-web/src/player/{PlayerPage,VideoPlayer}.tsx`。测试延伸相应 workspace 的现有测试。

- [x] 先写客户端和界面测试，断言仅草稿可选 VTT，已有视频单独补传不重传视频，电影或单集视频先成功且字幕失败时可单独重试，已发布仍有下载入口。播放器断言可空默认原生轨道、切集更新字幕、无字幕时无额外轨道及历史进入保持手动播放。运行相应 workspace 测试，预期字幕能力尚不存在。
- [x] 共享 API 客户端增加上传和删除的版本化方法。后台复用单一字幕选择器，在电影和单集的视频区下方显示待保存、已保存和错误状态。已有媒体保留预览，下载链接使用授权下载地址。按更新后的版本提交当前草稿中每一步，保留已完成的操作并正确提示失败。
- [x] 播放器把 `subtitle_url` 绑定到原生 `<track kind="subtitles" default>`。确保轨道随视频源切换，字幕失败不设置视频错误，不修改视频的播放触发条件。
- [x] 运行 `npm test --workspaces` 与 `npm run build --workspaces`，确认全部 workspace 通过。

### 任务 4：MCP 为电影和单集上传字幕

**文件：** `backend/src/auth/mcp.rs`、`backend/tests/mcp_auth_test.rs`、`mcp/src/tools/uploads.ts`、`mcp/src/services/{movie-harbor-client,upload-stream}.ts`、`mcp/tests/{upload-publish-tools,server}.test.ts`。

- [x] 先写后端 MCP 路由白名单测试及工具测试，断言缺确认、越过允许目录、过期版本、非草稿、单集归属不匹配、已有字幕欠缺替换意图都拒绝。成功上传返回资产及电影或单集版本。运行 `npm run test:mcp` 与 Rust MCP 鉴权测试，预期新工具和新入口尚未提供。
- [x] 注册 `upload_movie_subtitle` 和 `upload_episode_subtitle`，沿用 `confirmed: true`，默认首次上传，已有字幕时需要显式 `replace: true`。使用现有路径策略、文件身份检查和流式客户端。字幕校验由同一后端上传接口执行，不走视频转码、视频容量查询或生成文件删除。
- [x] 白名单只为指定 POST 字幕路径放行 MCP 凭据。普通管理员继续使用 Cookie 和 CSRF，下载继续只接受管理员会话。
- [x] 运行 `npm run test:mcp`、`npm run build:mcp` 与 Rust MCP 鉴权测试，核对请求、响应和错误映射。

### 任务 5：实际浏览器验收及使用文档

**文件：** `tests/e2e/playback.spec.ts`、`tests/e2e/mcp.spec.ts`、`README.md`、`docs/guides/codex-mcp.md`。

- [x] 增加跨服务场景，覆盖后台保存 VTT、真实原生字幕轨加载、切集、草稿拒绝公开访问、私密退出后拒绝、管理员下载 GET 与 Range 的附件和字节范围，以及 MCP 字幕写入。运行聚焦的隔离 Compose 与 Playwright 验收，读取结果。
- [x] 记录 WebVTT 格式、草稿编辑与下载权限，以及电影和单集字幕工具的输入与示例。
- [x] 运行 `cargo fmt --manifest-path backend/Cargo.toml --all -- --check`、`cargo clippy --manifest-path backend/Cargo.toml --workspace --all-targets -- -D warnings`、真实 PostgreSQL 的 Rust 工作区测试、前端和 MCP 的测试与构建、`npm run test:e2e`、相关文档契约和 `git diff --check`。根据每条实际结果报告交付状态。
