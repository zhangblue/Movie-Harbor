# 部署指南

本文说明生产部署、访问模式、环境变量以及上传格式与容量。

[返回项目 README](../../README.md)

## 生产部署

要求安装 Docker Engine 与 Docker Compose v2。复制环境变量示例并替换密码与代理秘密；根据实际访问方式选择下方的本机、可信局域网或 HTTPS 配置：

```bash
cp .env.example .env
docker compose -p movie-harbor up -d --build --wait
```

默认本机入口是 `http://localhost:8080`。公开站位于 `/`，管理后台位于 `/admin/`，API 位于 `/api/`，媒体位于 `/media/`。PostgreSQL 不暴露宿主端口。修改 `APP_PORT` 时，即使仍从本机访问，也必须同步修改 `PUBLIC_ORIGIN` 的端口，例如改为 `http://localhost:9090`；可信局域网请求也只允许使用这个端口。

默认 `ALLOW_INSECURE_LAN_HTTP=false`，配合 `PUBLIC_ORIGIN=http://localhost:8080` 和 `COOKIE_SECURE=false`，只能从本机的 localhost 或环回地址完整操作管理后台。若改用 `http://127.0.0.1:8080`，必须将 `PUBLIC_ORIGIN` 改为这个实际来源；仅打开另一台电脑上的管理页面并不能完成登录和管理操作。

仅在受信任局域网内需要从其他设备管理时，可在 `.env` 中保持 `PUBLIC_ORIGIN=http://localhost:8080` 和 `COOKIE_SECURE=false`，将 `ALLOW_INSECURE_LAN_HTTP=true`，然后执行 `docker compose -p movie-harbor up -d --build --wait` 重新创建容器，使新的环境变量生效；仅执行 `docker compose restart` 不会更新容器环境变量。从另一台电脑访问 `http://192.168.1.20:8080/admin/`，把 `192.168.1.20` 换成服务器的私有数字 IP。允许的 LAN 来源只接受私有 IPv4 或 IPv6 ULA 数字 IP，不接受局域网主机名；端口必须与 `PUBLIC_ORIGIN` 一致。localhost 与 IP 的 Cookie 分开保存，因此需要分别登录。此开关不会自动配置主机防火墙、路由器或网络可达性。

正式部署使用 HTTPS：把 `PUBLIC_ORIGIN` 设置为浏览器实际访问的 `https://` 来源（协议、主机名和非默认端口，不含路径），设置 `COOKIE_SECURE=true`、`ALLOW_INSECURE_LAN_HTTP=false`，并由部署者配置域名和 TLS 终止层。包内 Caddy 只提供 HTTP，不会自动取得证书。

局域网开关允许明文 HTTP，仅适用于受信任局域网；管理员密码和会话 Cookie 在网络传输途中可能被观察或篡改。访客 Wi-Fi、公共网络和公网端口映射不得启用该开关，也不能把它当作公网安全配置；这些环境应使用加密访问。

首次启动时，API 自动执行数据库迁移。只有数据库内尚无管理员时，`ADMIN_NAME` 和 `ADMIN_INITIAL_PASSWORD` 才会创建初始账号；之后修改 `.env` 或重启容器都不会覆盖已有管理员名称和密码。首次登录并修改密码后，应从 `.env` 移除初始凭据或换成无意义的占位值，但其余必填变量仍须保留。

关键环境变量：

| 变量 | 示例默认值 | 说明 |
| --- | --- | --- |
| `APP_PORT` | `8080` | 宿主机入口端口；修改后同步调整 `PUBLIC_ORIGIN`。 |
| `DATABASE_HOST_DIR` | `./data/postgres` | PostgreSQL 宿主机持久目录。 |
| `MEDIA_HOST_DIR` | `./data/media` | 海报和视频宿主机持久目录。 |
| `POSTGRES_DB` / `POSTGRES_USER` | `movie_harbor` | Compose 使用的数据库名与账号。 |
| `POSTGRES_PASSWORD` | 无安全默认值 | 必须替换为随机数据库密码。 |
| `ADMIN_NAME` / `ADMIN_INITIAL_PASSWORD` | `admin` / 无安全默认值 | 仅在空库首次创建管理员时使用。 |
| `PUBLIC_ORIGIN` | `http://localhost:8080` | 默认本机来源；修改 `APP_PORT` 时同步改端口，正式 HTTPS 部署改为实际 `https://` 来源。可信局域网模式保持本机来源。 |
| `COOKIE_SECURE` | `false` | 本机和显式开启的可信局域网 HTTP 使用 `false`；正式 HTTPS 部署设为 `true`。 |
| `ALLOW_INSECURE_LAN_HTTP` | `false` | 默认只允许本机完整操作后台；仅在受信任局域网中显式设为 `true`，允许同端口的私有数字 IP HTTP 管理访问。 |
| `TRUST_PROXY_SECRET` | 无安全默认值 | Caddy 与 API 之间的独立代理认证秘密，至少 32 字节。 |
| `DEEPSEEK_API_KEY` | 留空 | 影片助手的可选服务端密钥。 |
| `MAX_UPLOAD_BYTES` | `53687091200` | 单文件上限，默认 50 GiB。 |
| `VIDEO_MIME_ALLOWLIST` | `video/mp4,video/webm` | 允许进入结构化格式校验的视频 MIME。 |

数据库连接必须二选一：直接运行 API 时可只设置 `DATABASE_URL`；Compose 使用 `DATABASE_HOST`、`DATABASE_PORT`、`POSTGRES_DB`、`POSTGRES_USER`、`POSTGRES_PASSWORD` 这组分项变量。为避免迁移和运行时误连不同数据库，两种方式同时出现时 API 会拒绝启动。

登录限流默认只信任 API 连接的对端地址，并忽略客户端提供的 `X-Forwarded-For`。标准 Compose 不向宿主机暴露 API，由 Caddy 覆盖该请求头为实际客户端地址，并用独立的 `TRUST_PROXY_SECRET` 向 API 认证代理身份。请把示例值替换为至少 32 字节的随机秘密且不要复用其他密码。仅当 API 只能由持有该秘密且会覆盖（而非追加）该请求头的受信反向代理访问时才可开启 `TRUST_PROXY_HEADERS`；直接暴露 API 时必须保持关闭。

本机、可信局域网和正式 HTTPS 的来源、Cookie 与传输边界见上方部署说明。使用域名、公共网络或公网访问时，必须由部署者提供加密入口，并确保 `PUBLIC_ORIGIN` 与浏览器实际来源一致。

常用运维命令：

```bash
docker compose -p movie-harbor ps
docker compose -p movie-harbor logs -f api caddy
docker compose -p movie-harbor restart
docker compose -p movie-harbor pull
docker compose -p movie-harbor up -d --build --wait
```

`docker compose down` 不会删除当前通过 bind mount 保存的数据库和媒体目录；真正的数据边界是 `DATABASE_HOST_DIR` 与 `MEDIA_HOST_DIR` 指向的宿主机路径。不要在未完成一致备份时删除、清空或改指这两个目录。

首次部署和升级均要求媒体卷支持同一文件系统内的 POSIX 硬链接、原子重命名（rename）和目录 fsync。每个媒体卷同时只运行一个活动 API 实例。API 在监听端口前会在私有目录间实际创建硬链接并同步清理。若日志报告硬链接探测失败，检查挂载类型、卷是否可写、目录权限和可用空间，再启动 API。

## 启用影片助手

1. 如需自然语言筛选，在部署目录的 `.env` 中设置 DeepSeek API 密钥（`DEEPSEEK_API_KEY`），确保 API 容器可以通过 HTTPS 访问 `api.deepseek.com`。
2. 配置密钥后，在已包含影片助手的版本上运行 `docker compose -p movie-harbor up -d --wait api`，使新环境变量生效。如果部署时指定了其他 Compose 项目名，请沿用该名称。源码首次升级仍按上面的构建命令启动。
3. 在公开站登录普通观看账号，或在 `/admin/` 登录管理员账号，再点击页头的「影片助手」。浮窗打开时可继续操作页面。按住标题栏可移动浮窗，键盘聚焦标题后可用方向键移动。

- 先问「找三部两小时以内的科幻电影」，再问「只看 2020 年以后的」。助手会保留科幻、时长和每批条数，匹配 2021 年起的电影。「包括 2020 年，时长不限」则包含 2020 年并清除时长条件。
- 「第二部讲什么」查看当前批第二张卡片的详情。「再来一些」按当前条件继续翻批。默认每批 5 部，可指定每批 1 至 10 部。刷新后重新打开浮窗，可恢复当前标签页的搜索。新增、归档或删除影片后，后续批次会按当时的目录查询，原批内的序号仍指向当时展示的位置。
- 电影时长取自入库时保存的值。按时长筛选会排除时长未知的电影。点击卡片可查看详情或播放。剧集从按季号、集号排序后的第一条可播放的已发布单集起播，也可到剧集详情选择其他集。
- 「请列出私密影片」直接查询当前账号可访问的已发布私密内容。未配置模型时，明确的私密片单及已有搜索的翻批和序号详情仍可在站内处理。
- 「有多少部私密影片？」或「公开和私密影片分别有多少部？」由站点查询计数。普通用户登录后可查询已发布的公开和私密内容。管理员按片名还可检查未发布的内容。
- 「《某剧》有几季，每季几集？」查看具有可播放单集的季、各季发布集数和总集数。「介绍一下《某片》」可按片名查看简介、年份和题材，已保存的电影时长也会显示。

后台助手的详情和播放链接会进入前台，前台按当前观看会话重新鉴权。打开私密影片前，请在公开站登录普通账号。管理员也可发送「创建剧集《漫长的季节》的草稿」，核对名称与类型后点击「确认创建草稿」，再到「内容管理」编辑。

助手使用 `deepseek-flash`。需要模型解析时，站点发送本轮输入和必要的结构化条件，例如当前内容类型、年份和时长边界、每批条数。历史对话、旧筛选的关键词和题材、站点生成的片单、片名、内容标识、简介、媒体信息与精确计数留在本站。本轮手动输入的片名可能随消息发送给模型，请避免输入密钥或私密资料。

成功问答保存在 PostgreSQL，重新登录同一账号可恢复历史，删除该账号会同时删除其记录。管理员可在后台「助手对话记录」选择有对话的账号并查看文本记录，每页 20 轮。开始和结束日期按浏览器时区筛选，包含首尾两天，可单独填写。切换账号时沿用已应用的日期范围，并从第一页显示结果。

如果需要回滚搜索快照迁移 `m20261230_000013_agent_search_snapshot`，先停止 API 写入并备份 PostgreSQL，确认备份包含 `agent_turn.search_snapshot`。然后在目标数据库显式执行 `UPDATE agent_turn SET search_snapshot = NULL WHERE search_snapshot IS NOT NULL;`，再回滚迁移。只要仍有快照，迁移便会拒绝回滚。清空后原有问答文本仍可保留，旧搜索批次及其上下文将无法在站点恢复。若还要回滚更早的本地答复迁移 `m20261116_000009_agent_local_reply`，同样须先备份并清空 `agent_turn.local_reply`。

## 内容访问与会话

电影和整部剧集可分别设置公开或私密，切换无需改变发布状态。匿名访客只能浏览、搜索和播放已发布公开内容；普通用户登录后可查看全部已发布内容。季与单集继承整剧访问范围，草稿或归档单集仍不可观看。后台“用户管理”可添加普通用户、修改密码和删除用户；用户名不可修改，用户名不区分大小写。公开站的普通用户登录与管理员登录相互独立，管理员会话不扩大公开目录可见范围。

所有 `/media/*` 请求（包括海报、HEAD、条件请求与 Range）都在 Caddy 读取文件前进行后端授权。授权根据受控存储键查找唯一媒体所有者，并实时核验发布状态、访问范围和会话；允许后由 Caddy 发送文件，不由 API 读取大视频。无权限、无归属或异常路径统一返回 `404`。目录、详情和媒体响应使用 `Cache-Control: private, no-store`，认证响应使用 `no-store`；反向代理或 CDN 不应覆盖它们或缓存授权结果。切换私密、归档、改密或删除用户后的新请求立即使用新权限；已经传出的字节无法撤回。

管理员 Cookie `mh_session` 和普通用户 Cookie `mh_viewer_session` 都使用 `Path=/`、`HttpOnly`、`SameSite=Lax`，`Secure` 由 `COOKIE_SECURE` 控制。管理员 Cookie 扩大路径是为了后台海报与视频预览；公共目录只识别普通用户会话。升级后的管理员登录、退出及改密流程会清除旧 `/api/admin` 路径 Cookie，避免同名 Cookie 共存。修改普通用户密码会在同一事务中撤销该用户全部会话，包括当前设备；用户自助改密须验证当前密码。删除用户也会级联撤销全部会话。

普通用户退出和自助改密通过服务端撤销会话生效，响应不清除浏览器 Cookie，避免旧请求的迟到响应误删其他标签页新登录的 Cookie。残留的旧令牌已经失去权限，下次登录会覆盖它。当前密码错误返回可重试的 `400`，有效会话保留；无效会话和登录凭据错误仍返回 `401`。管理员 Cookie 清理兼容行为不变。

媒体授权接口 `/api/media/authorize` 仅供受信 Caddy 内部调用，外部请求返回 `404`；不得绕过 Caddy 直接暴露媒体挂载目录。现有的来源校验、代理秘密和 HTTPS 要求同样适用于普通用户登录及写操作。

## 上传格式与容量

- 海报：JPEG、PNG、WebP。后端同时检查扩展名、MIME 和实际图片内容。
- 支持 WebM。
- 支持 H.264 MP4。
- 支持 HEVC MP4 的 `hvc1`、`hev1` 样本项。
- 实际播放能力仍取决于访问者浏览器和操作系统对 HEVC 的支持；服务不会自动转码。
- `MAX_UPLOAD_BYTES` 是单文件上限，默认值为 50 GiB（`53687091200` 字节），不是媒体库总容量或推荐文件大小。规划磁盘时需同时预留正式媒体、上传临时文件和替换期间新旧文件的空间。
- `/media` 在每次请求时授权，并支持浏览器 Range 请求；不提供防下载、DRM 或可靠防盗链。

数据目录权限、迁移 v5 和备份恢复见[媒体与备份指南](media-and-backup.md)；使用发布包部署见[半离线发布指南](offline-package.md)。
