# 开发指南

本文说明源码环境、测试与构建、E2E 隔离与清理、UI Demo 和项目目录。

[返回项目 README](../../README.md)

## 开发与验收

源码开发需要 Rust stable（支持 Rust 2024 edition）、Node.js 24、npm、Docker Engine 和 Docker Compose v2。运行 MCP 与完整 E2E 还需要 Python 3.11–3.14、uv（CI 使用 0.12.11）和 FFmpeg。首次进入仓库先安装前端依赖并启动隔离测试数据库。

```bash
npm install
docker compose -f docker-compose.test.yml up -d postgres
```

单元测试与构建：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
TEST_DATABASE_URL=postgresql://postgres:postgres@127.0.0.1:55432/movie_harbor_test cargo test --workspace
npm test --workspaces
npm run build --workspaces
npm run test:mcp
npm run build:mcp
```

旧版测试曾在中断时遗留按测试套件命名的 schema。确认没有 Movie Harbor 测试正在运行后，可用 `psql "$TEST_DATABASE_URL" -f backend/tests/cleanup_test_schemas.sql` 仅清理本项目已知前缀的遗留 schema；脚本不会匹配其他项目或普通业务 schema。

完整 E2E 会为每次运行生成以 `mh-task15-e2e-` 开头的唯一 Compose 项目名，并在被忽略的 `tests/e2e/.generated/runs/` 下创建带所有权标记的唯一运行目录。该目录内的 PostgreSQL 与媒体子目录会被显式传给 Compose 和 Playwright；验证生命周期与持久化后，runner 先正常停止该轮服务，再用只挂载这两个已验证 bind 目录的临时 root 容器清空容器属主文件。该步骤成功后才会 down 精确项目，并由宿主重新验证所有权标记和路径后删除已清空的本轮目录。测试不会读取或修改生产默认的 `data/postgres` 和 `data/media`；若容器内清理失败，runner 会保留已停止的项目与目录并明确报错，不会尝试宿主权限兜底。

Playwright 在收集阶段读取测试目录的忽略规则，跳过 `.generated/`。测试中的媒体列表、文件大小与暂存条目通过固定 UID `10001:10001` 的只读隔离容器观察，保留 API 专属目录权限；读取失败会使断言失败。导出往返用例通过已认证 API 下载本轮的小型媒体夹具，再由宿主 CLI 导入。

```bash
npx playwright install chromium
npm run test:e2e
```

设置 `E2E_KEEP=1` 可在失败后跳过全部清理，保留隔离容器和本轮目录供排查；runner 会在终端打印本轮的完整项目名、绝对运行目录、媒体目录和数据库目录。人工收尾时也必须遵循 runner 的顺序：先停止该精确项目，再用临时 root 容器只挂载并清空输出中的媒体和数据库目录、恢复宿主权限，成功后对该项目执行 `docker compose down --volumes --remove-orphans --rmi local`，清理本轮构建镜像后再删除对应的运行目录。不要先 down 后直接用宿主递归删除容器属主目录，也不要把生产默认目录传给清理容器。

## GitHub 自动化检查

[自动化检查工作流](../../.github/workflows/ci.yml) 在推送到 `main`、创建或更新 PR 时运行，也可从 GitHub 的 Actions 页面选择“自动化检查”手动运行。

检查分为三个独立任务：

- **前端、MCP 与工具契约**：使用 Node.js 24 按根目录的 npm 锁文件安装前端依赖，并用 uv 按 `mcp/uv.lock` 准备 Python 环境。校验工作流，运行根 Node 契约（含半离线发布工具和 E2E 安全规则）、全部前端与共享包测试和构建，以及 MCP 测试和构建。
- **Rust 与 PostgreSQL**：使用与后端镜像一致的 Rust 1.91.0，运行格式、Clippy 和全部 Rust 测试；临时 PostgreSQL 17 服务提供真实事务、迁移与约束验证。
- **隔离 Compose 与浏览器验收**：安装 FFmpeg 和 Chromium，执行现有 `npm run test:e2e`，覆盖跨服务流程及重启持久化。数据库、媒体和凭据由 runner 在本轮隔离目录生成。

所有任务仅有仓库读取权限，无须配置生产 Secrets。相同分支的新运行会取消旧运行；第三方 Action 固定提交摘要。E2E 失败时，浏览器报告和 trace 在 Actions 附件中保留 7 天，供定位失败步骤。

推送工作流后，在仓库 Actions 页面确认首次运行结果。若需要禁止检查失败的 PR 合并，可在 GitHub 的分支规则中将上述三个任务设为必需检查。

## 播放器错误与恢复验收

电影与单集播放器共用中文失败提示：网络中断、诊断超时、媒体服务异常、内容不存在或暂时无法访问，以及浏览器解码问题。错误原因在视频下方显示，并提供“重新加载视频”；缓冲持续 800 毫秒才显示提示，等待达到 15 秒提供重载入口。

重载前只对同源媒体执行 HEAD 检查，不下载视频正文。会话与媒体检查最多等待 5 秒；重载成功后恢复有效位置，等待用户点击播放。尚未选择继续或从头播放的访客保留原选择，重载产生的归零不覆盖旧进度。

相关测试集中于公开站的 `playbackFailure.test.ts`、`VideoPlayer.test.tsx` 和 `PlayerPage.test.tsx`；隔离 E2E 的 `playback.spec.ts` 验证服务失败后的中文提示、人工恢复及不可访问媒体的安全文案。

## 查看 UI Demo

Demo 使用模拟数据，用于审核访客首页、管理后台和添加剧集页面，不连接真实后端。

在项目根目录执行：

```bash
python3 -m http.server 4173 --directory demo --bind 127.0.0.1
```

服务启动后，可访问以下页面：

- 访客首页：http://127.0.0.1:4173/?view=home
- 管理后台：http://127.0.0.1:4173/?view=admin
- 添加剧集：http://127.0.0.1:4173/?view=series-editor

停止服务时，在运行服务的终端按 `Ctrl+C`。

如果 `4173` 端口已被占用，可以更换端口，例如：

```bash
python3 -m http.server 4174 --directory demo --bind 127.0.0.1
```

此时将访问地址中的端口同步改为 `4174`。

## 目录结构

```text
backend/                    Axum API、迁移与后端测试
backend/src/admin_content/  电影与剧集统一管理列表和分页
backend/src/admin_export/   全量内容只读快照与 JSON 导出
backend/src/content.rs      跨内容类型的字段与生命周期基础规则
backend/src/route_params.rs 公共 UUID 路由参数解析
frontend/public-web/        公开 React 应用
frontend/admin-web/         管理后台 React 应用
frontend/packages/          共享 API 客户端与 UI
tests/e2e/                  Playwright 跨服务验收
demo/                       已审核的静态 UI Demo
tools/                      半离线发布包构建入口与核心工具
dist/offline/               构建生成且被 Git 忽略的半离线归档输出目录
docs/superpowers/           产品规格与实现计划
```

数据库结构与迁移说明见[数据库表设计](database-schema.md)。
