## 新功能清单

<!-- 发布前补充这一版的新功能。如有缺陷修复，增加 bug fix 小节。 -->

## 下载与校验

在目标机运行 `uname -m`，按 CPU 架构选择部署包。

| 目标机 CPU | 部署包 | SHA-256 |
| --- | --- | --- |
| Intel / AMD 64 位（`x86_64`） | [Linux AMD64](https://github.com/@REPOSITORY@/releases/download/@TAG@/movie-harbor-offline-linux-amd64-@VERSION@.tar.gz) | [AMD64 校验文件](https://github.com/@REPOSITORY@/releases/download/@TAG@/movie-harbor-offline-linux-amd64-@VERSION@.tar.gz.sha256) |
| ARM 64 位（`aarch64`） | [Linux ARM64](https://github.com/@REPOSITORY@/releases/download/@TAG@/movie-harbor-offline-linux-arm64-@VERSION@.tar.gz) | [ARM64 校验文件](https://github.com/@REPOSITORY@/releases/download/@TAG@/movie-harbor-offline-linux-arm64-@VERSION@.tar.gz.sha256) |

将包和对应的校验文件放在同一目录。AMD64 执行 `sha256sum -c movie-harbor-offline-linux-amd64-@VERSION@.tar.gz.sha256`。ARM64 将命令中的 `amd64` 换为 `arm64`。

## 部署与升级

- 首次部署时，校验并解压部署包，运行 `./load-images.sh`。复制 `.env.example` 为 `.env`，完成配置后运行 `docker compose up -d --no-build --wait`。
- 升级已有部署时，先停止写入并备份数据库与媒体。单独解压和加载新镜像，复用原 Compose 项目、配置及数据目录，按指南切换版本。[半离线部署指南](https://github.com/@REPOSITORY@/blob/@TAG@/docs/guides/offline-package.md)
- 包含 API、公开站和管理后台三个镜像。目标机仍需从 Docker Hub 获取 `postgres:17-alpine`、`caddy:2.10-alpine` 和 `alpine:3.22`。
