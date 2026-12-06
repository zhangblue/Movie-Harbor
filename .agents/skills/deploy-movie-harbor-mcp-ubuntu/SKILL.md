---
name: deploy-movie-harbor-mcp-ubuntu
description: 用户要求部署、更新或回滚 Ubuntu 上的 Movie Harbor Streamable HTTP MCP 服务时使用。涵盖镜像交付、只读验收，以及本次部署在本机和 Ubuntu 产生的临时文件清理。
---

# 部署 Ubuntu 上的 Movie Harbor MCP

通过 SSH 别名 `ubuntu` 管理 `/home/zhangdi/works/movie_harbor/mcp-serve` 下的 Compose 服务 `mcp`。在用户要求实际部署时执行以下流程。项目的部署配置位于仓库的 `mcp/Dockerfile.http`、`mcp/compose.http.yml` 和 `mcp/config.http.env`。

Codex、Cline 等客户端通过局域网直连 `http://192.168.250.106:8082/mcp`。客户端只需配置 URL 和 Streamable HTTP 传输方式，服务接受任意可达源 IP 的无令牌调用。SSH 用于部署管理。仅 MCP 访问视频网站管理 API 时，才从 Ubuntu 服务目录权限为 0600 的 `credentials.env` 读取 `MOVIE_HARBOR_MCP_API_KEY`。

## 准备和交付

1. 核对用户要部署的代码版本，并在该版本的 `mcp/` 下用 `uv sync --locked --python 3.12` 安装依赖，再运行 `uv run --locked python -m unittest discover -s python_tests -v`。媒体相关用例需要 FFmpeg 和 FFprobe。在 Ubuntu 服务目录用 `docker compose ps` 核对服务，记录当前镜像标签与镜像 ID，以及本次需要修改的配置项，供回滚使用。若服务目录尚未初始化，依据仓库的 `docs/guides/codex-mcp.md` 配置；网站管理密钥仅从获授权的来源获取。
2. 从仓库根目录用 `mcp/Dockerfile.http` 构建 Linux AMD64 镜像。为每个不同的构建使用唯一标签，保留运行中镜像和上一个可回滚版本。可用以下管道直接传输镜像，避免在任一端生成镜像压缩包。在支持 pipefail 的 shell 内运行，先将 IMAGE 设置为本次完整标签。

   ```bash
   set -o pipefail
   docker buildx build --platform linux/amd64 --load -f mcp/Dockerfile.http -t "$IMAGE" .
   docker save "$IMAGE" | gzip -1 | ssh ubuntu 'bash -o pipefail -c "gzip -dc | docker load"'
   ```

3. 核对两端镜像 ID。在服务目录的 `.env` 中仅更新 `MOVIE_HARBOR_MCP_IMAGE`。如果本次代码依赖 Compose 或配置模板的改动，先比对并备份受影响的文件，再应用必要改动。用 `docker compose config --quiet` 检查配置，通过后执行 `docker compose up -d --no-build mcp`。

## 验收与回滚

等待容器就绪，在有限次数内重试只读探测。从客户端向 `http://192.168.250.106:8082/mcp` 发送无令牌请求，依次验证 `initialize`、`tools/list` 和 `tools/call` 调用 `list_genres`。检查 JSON-RPC 错误和工具结果的 `isError`，按部署版本核对工具清单。在 Ubuntu 上匿名访问 `http://127.0.0.1:8080/api/admin/genres` 应返回 401 或 403，通过 MCP 调用 `list_genres` 应成功。保持令牌、Authorization 请求头和凭据文件内容不进入命令日志。若此次更新涉及上传目录，再核对容器对 `movie_tmp` 的只读挂载。

若新版本未通过验收，恢复本次修改的配置及原镜像，重新启动同一服务并执行相同的只读验收。若回滚也失败，报告仍需恢复的具体项目，保管恢复所需的备份。

## 每次部署都要清理

- 部署开始时为本次运行登记本机和 Ubuntu 上创建的临时路径。优先流式传输；确需落盘时，用 `mktemp -d` 创建权限为 0700 的专属目录，把镜像包、配置传输副本、探测脚本、测试输出和构建日志放在其中。复制正式配置时区分待安装的临时副本和生效文件。
- 正常结束、构建或传输失败、验收失败、回滚及中断都走清理步骤。在执行脚本中用退出处理或 `finally` 兜底；SSH 断开后，重连并核对远端清单。先完成需要临时备份的恢复操作，再删除备份。回滚失败仍需的备份移至权限受限的恢复位置，记录路径和用途。
- 仅删除清单中由本次创建且归属已核实的文件或专属目录。若创建过临时 Git worktree，用 `git worktree remove` 正常注销。上传素材目录 `/home/zhangdi/works/movie_harbor/movie_tmp` 由用户管理，即使目录名含 tmp 也必须保留。必须在其中做探测时，使用本次独占的测试文件并单独登记。保留服务的 `.env`、`config.env`、`compose.yml`、`credentials.env`、`state/` 和回滚镜像。禁止按前缀、通配符或 Docker 全局 prune 清理共享资源。
- 逐项在文件所在主机验证已登记的临时路径消失，同时检查符号链接；最后核对服务状态。清理失败时报告主机、残留路径和原因，待可访问后继续。完成报告包含生效镜像、验收结果、本机与 Ubuntu 的清理结果，以及需要保留的恢复备份。
