# Codex 视频入库 MCP 指南

[返回 README](../../README.md)

Movie Harbor MCP 是部署在 Ubuntu 上的 Streamable HTTP 服务。它让 Codex 用一组独立工具检查、转换和上传本地视频，创建电影或电视剧草稿，并在你再次确认后发布。视频按流上传，不会作为 Base64 或对话内容交给模型。

## 可调用函数

使用下表按操作查找工具。

### 文件检查与转换

| 函数 | 作用 |
| --- | --- |
| `inspect_video` | 只读检查本地视频的容器、编码、音轨、字幕轨、秒数时长及上传兼容性，返回需要时的转换方案。 |
| `validate_poster` | 只读检查用户提供的本地海报格式与基本结构；上传后的服务端完整解码是最终校验。 |
| `convert_video` | 单独确认后，将不兼容视频转换为受控目录中的 MP4，保留原视频。 |
| `delete_generated_video` | 仅删除由 MCP 转换生成且文件身份仍匹配的视频，不删除原视频。 |

### 内容与题材查询

| 函数 | 作用 |
| --- | --- |
| `search_movies` | 按名称查询电影候选，返回状态、版本、访问范围、整数分钟时长及海报和视频是否存在；不自动选择或合并。 |
| `search_series` | 按名称查询剧集候选，返回状态、版本、访问范围、海报是否存在及季、集数量；不自动选择或合并。 |
| `get_series_structure` | 只读获取指定剧集的季、单集、集名、秒数时长、状态、版本及视频是否存在。 |
| `list_missing_videos` | 按电影或具体单集分页查找缺视频的内容，返回位置、状态、版本和访问范围。 |
| `get_system_overview` | 读取系统采样时间、应用版本、内容与用户统计、媒体卷容量、备份状态和告警。 |
| `list_genres` | 只读列出全部题材，包括启用和停用项。 |

### 创建与元数据维护

| 函数 | 作用 |
| --- | --- |
| `create_genre` | 创建题材；精确同名的启用项直接复用，停用同名项交由管理员处理。 |
| `stage_poster` | 验证并暂存本地海报，返回有有效期的凭证，供创建电影或剧集时绑定海报。 |
| `create_movie` | 使用名称、简介、年份、题材、整数分钟时长和暂存海报凭证创建电影草稿；默认公开，也可选择私密。 |
| `create_series` | 使用名称、简介、年份、题材和暂存海报凭证创建剧集草稿；默认公开，也可选择私密，季和单集需另行创建。 |
| `create_season` | 在指定剧集下创建一个季，可提供 `name` 自定义季名，使用剧集版本进行并发校验。 |
| `set_season_name` | 修改已有季的显示名称，可清空以恢复默认名称。 |
| `create_episode` | 在指定季下按集号、名称和秒数时长创建单集草稿；时长自动按分钟四舍五入，最少 1 分钟，访问范围继承整剧。 |
| `update_movie_metadata` | 按电影 ID 和版本修改草稿中明确提交的名称、简介、年份、题材或整数分钟时长。 |
| `update_series_metadata` | 按剧集 ID 和版本修改草稿中明确提交的名称、简介、年份或题材。 |
| `update_episode_metadata` | 按剧集、季、单集 ID 和单集版本修改草稿的集号、名称或时长；提交时长时自动按分钟四舍五入，最少 1 分钟。 |
| `update_content_synopsis` | 统一修改电影或剧集简介；已发布内容自动归档并转为草稿，已归档内容自动转为草稿，修改后保持草稿状态。 |

### 视频与字幕上传

| 函数 | 作用 |
| --- | --- |
| `upload_movie_video` | 将本地兼容视频流式上传到电影的空视频槽，不覆盖已有视频，不自动发布。 |
| `replace_movie_video` | 按确认计划流式替换电影已有视频，成功后同步移除旧视频，不自动发布。 |
| `upload_episode_video` | 将本地兼容视频流式上传到指定单集的空视频槽，不覆盖已有视频，不自动发布。 |
| `replace_episode_video` | 按确认计划流式替换指定单集已有视频，成功后同步移除旧视频，不自动发布。 |
| `upload_movie_subtitle` | 上传本地 WebVTT、SSA 或 ASS 字幕。必要时先将电影转为草稿。已有字幕时须明确确认替换。 |
| `upload_episode_subtitle` | 上传本地 WebVTT、SSA 或 ASS 字幕。必要时先将指定单集转为草稿，并校验所属剧集和季。已有字幕时须明确确认替换。 |

可单独为已有视频的电影或单集补传字幕。提供允许目录中的 UTF-8 WebVTT（`.vtt`）、SSA（`.ssa`）或 ASS（`.ass`）文件，最大 5 MiB。确认目标和文件后，工具使用 `confirmed: true` 及目标的当前版本。替换已有字幕仍需明确确认并提交 `replace: true`。

字幕上传确认同时授权必要的状态转换。已发布内容会先归档，再转为草稿，从归档到重新发布期间暂时无法播放。已归档内容直接转为草稿。单集转换只改变该集的状态，整剧版本会随单集操作更新。上传使用转换后返回的新版本。成功后仍为草稿，重新发布须独立确认。若转换成功但上传失败，工具会报告已确认的草稿状态和版本。

为电影首次补传字幕时，`upload_movie_subtitle` 接收电影 ID、当前版本、文件路径和确认值。

```json
{
  "movie_id": "11111111-1111-4111-8111-111111111111",
  "version": 3,
  "path": "/media-input/coastal-letters.zh.vtt",
  "confirmed": true
}
```

为单集替换字幕时，`upload_episode_subtitle` 还需要所属剧集与季的 ID、剧集当前版本，以及明确的替换意图。

```json
{
  "series_id": "22222222-2222-4222-8222-222222222222",
  "season_id": "33333333-3333-4333-8333-333333333333",
  "episode_id": "44444444-4444-4444-8444-444444444444",
  "series_version": 8,
  "version": 4,
  "path": "/media-input/coastal-letters-s01e02.zh.ssa",
  "replace": true,
  "confirmed": true
}
```

### 访问范围、海报与生命周期

| 函数 | 作用 |
| --- | --- |
| `set_content_visibility` | 在任意生命周期状态修改电影或整剧的公开、私密范围。季和单集继承整剧。 |
| `set_content_poster` | 用用户提供的本地图片为电影或整剧草稿补传或替换海报。替换成功会永久移除旧海报。 |
| `transition_content_lifecycle` | 独立确认后，把电影、整剧或指定单集转为已发布、已归档或草稿。 |
| `batch_publish_content` | 独立确认清单后一次发布最多 20 项，返回每项结果。 |
| `delete_content` | 预览并永久删除一部电影、整剧、季或单集及其关联媒体，确认后自动将需要下线的内容归档并转为草稿。 |

创建内容及视频上传前必须先确认完整入库计划；转换、入库和发布分别确认。公开草稿在发布前仍不可见。电影时长使用整数分钟；单集工具接收整数秒，写入时取整为整分钟对应的秒数。通用视频探测和转换保留秒数，所有写操作仍须遵守草稿编辑、版本校验和媒体独占约束。

## 从一条调用学习 Python 实现

可以先跟读 `list_genres`。这个只读工具的输入是空对象，网站响应是一组题材，最容易观察每一步的数据变化。

1. [server.py](../../mcp/movie_harbor/server.py) 中的 `call_tool` 收到名称和参数。客户端调用时的 `{}` 在 Python 中是一个空字典。
2. [workflow.py](../../mcp/movie_harbor/workflow.py) 的 `compile_workflow` 在启动时为每个工具建立一个 LangGraph 节点。调用时 `state["name"]` 决定进入哪个节点，LangChain 工具通过 `await` 等待对应的业务函数完成。
3. [content_catalog.py](../../mcp/movie_harbor/content_catalog.py) 中的 `list_genres` 调用 `read_genres`。它通过 [client.py](../../mcp/movie_harbor/client.py) 向网站发送 `GET /api/admin/genres`。只有这个下游请求携带网站密钥。
4. `result` 将题材列表放进 `structuredContent`，把中文摘要放进 `content`。工作流核对结果的字段后，协议层将两者返回给客户端。可在 [test_transport.py](../../mcp/python_tests/test_transport.py) 中观察空题材列表的完整往返，无需访问生产网站。

理解这条路径后，再阅读 [media.py](../../mcp/movie_harbor/media.py) 的上传流程和 [lifecycle.py](../../mcp/movie_harbor/lifecycle.py) 的版本检查。前者说明怎样逐块发送文件；后者说明为什么写入前要读取内容状态，及写入结果不确定时应如何回查。

在仓库根目录运行以下命令，安装锁定的依赖并执行 Python 测试。媒体测试用到 FFmpeg 和 FFprobe。

```sh
cd mcp
uv sync --locked --python 3.12
uv run --locked python -m unittest discover -s python_tests -v
```

本次迁移固定 LangChain 1.5.2、LangGraph 1.2.25 和 Python MCP SDK 2.3.0。直接依赖在 `pyproject.toml` 中声明，间接依赖和下载校验值保存在 `uv.lock` 中。

## 安装与更新

服务目录为 `/home/zhangdi/works/movie_harbor/mcp-serve`。视频、海报和字幕统一放在同级的 `movie_tmp`。容器以只读方式挂载素材，转换文件和登记信息保存在服务目录下的 `state/`。

在仓库根目录构建 Linux amd64 镜像，将镜像导入 Ubuntu 的 Docker。将 `mcp/compose.http.yml` 和 `mcp/config.http.env` 分别放到服务目录的 `compose.yml` 和 `config.env`。

```sh
docker buildx build --platform linux/amd64 --load -f mcp/Dockerfile.http -t movie-harbor-mcp:http .
docker save movie-harbor-mcp:http | gzip | ssh ubuntu 'gzip -dc | docker load'
```

在服务目录的 `.env` 中设置 `MOVIE_HARBOR_MCP_IMAGE` 为已导入的镜像标签。网站凭据写入权限为 0600 的 `credentials.env`，字段为 `MOVIE_HARBOR_MCP_API_KEY`。首次部署时，以 UID 1000 的服务用户创建 `state/generated`，然后运行 `docker compose up -d`。

服务仅监听 Ubuntu 的局域网地址。受信任局域网内的 Codex 客户端直接连接 `http://192.168.250.106:8082/mcp`。所有可连接此端点的设备均可调用管理工具。

客户端只需配置 URL。MCP 调用网站管理接口时使用 Ubuntu 上的专用凭据。需要本机 STDIO 模式时，`mcp/install.sh` 注册同一套 Python 工具。安装阶段使用 Node、uv、Codex CLI、FFmpeg 和 FFprobe，Ubuntu HTTP 容器只运行 Python 与媒体工具。

## 在 Codex 中使用

安装并重启 `movie-harbor` MCP 后，可以直接在 Codex 桌面版对话中提供 Ubuntu 上的文件绝对路径。例如，上传一部电影：

```text
上传影片 /home/zhangdi/works/movie_harbor/movie_tmp/movie.mp4，
影片名称是：示例电影，
海报是 /home/zhangdi/works/movie_harbor/movie_tmp/poster.webp
```

Codex 会先执行只读检查：验证视频和海报、查询 Movie Harbor 中的同名内容、读取现有题材，并为未提供的年份、简介和题材查询可靠互联网来源。随后会展示完整入库计划，包括本地文件路径、视频兼容性、整数分钟时长、访问范围、元数据来源以及将要执行的创建或替换动作。

核对计划后回复“确认”，Codex 才会暂存海报、创建草稿并上传视频。上传成功后内容仍是草稿；只有再次明确回复“发布”，Codex 才会调用 `transition_content_lifecycle` 发布指定内容。创建时默认使用公开访问范围，但公开草稿在发布前仍不能被访客访问。需要私密内容时，应在最初请求中明确说明“访问范围设为私密”。

新建电影或整剧时，Codex 同时按片名、年份和作品类型查询可选的豆瓣评分及演职人员，并将已核实资料和来源纳入原有入库计划。确认后随创建草稿一并保存。豆瓣评分使用原条目，导演、编剧、演员和角色可参考可信资料库或官方发行资料。没有可靠来源时省略对应资料，视频仍可上传。后台也可补录已有内容。

通过 MCP 补录时，现有的创建和更新工具都接受选填的 `screen_info`。更新只修改其中已提供的字段；设为 `null` 清空整组。已发布或已归档内容可单独补录这组资料，其他字段仍遵守各自的生命周期规则。

上传电视剧时同时提供剧名、季号、集号、视频路径和剧集海报路径。未提供单集名称时，Codex 会联网查询并在计划中列出来源。剧集、季、单集和单集视频分步创建。批量发布时可以在同一清单内明确选中单集和父剧集。

向指定的空草稿视频槽首次上传时，MCP 会检查音轨。发现不兼容的多音轨时，MCP 会告知用户，自动生成并校验兼容副本，然后上传。原视频保留。独立转换其他不兼容项时，先说明转换方案并取得确认。

## 典型操作流程

1. 在对话中提供视频路径、海报路径和已知元数据。
2. Codex 只读检查文件、目标内容和现有题材，并补全缺失元数据。
3. 核对完整计划；如需修改名称、类型、简介或访问范围，先提出修改。
4. 回复“确认”，授权计划中列明的创建与上传动作。
5. 等待上传结束并检查返回的草稿状态。
6. 需要上线时再回复“发布”，完成独立发布确认。

上传失败后先让 Codex 查询现有内容状态。已经成功创建的草稿或已经成功上传的视频会被保留；不要在未查询状态时反复要求重新创建，以免造成重复内容。

### 批量发布

可在对话中指定多部电影、同一季的若干集，或要求同时发布首批单集和整剧。Codex 先核对名称、季号、集号、当前版本和访问范围，再展示发布清单，等待独立的发布确认。

调用 `batch_publish_content` 时，传入 `confirmed: true` 和 `items`。每项提供 `content_type`（`movie`、`series` 或 `episode`）、`content_id` 和 `version`，单集还需 `series_id`、`season_id` 和确认时的父剧版本 `series_version`。同批单集先于整剧处理，父剧只有被明确列入清单才会发布。

结果按清单顺序列出发布成功、已发布或失败的条目。单项失败时其余目标继续接受校验，已成功的发布保留。遇到版本冲突或写入结果待确认时，先查询现状，再决定是否重试相应条目。

### 自定义季名称

创建季时可以用 `create_season` 的可选 `name`，例如「彩蛋」。修改已有季时，先用 `get_series_structure` 核对季 ID、当前名称和剧集版本，再对指定季调用 `set_season_name`，传入 `series_id`、`season_id`、剧集当前 `version`、`name` 和 `confirmed: true`。传 `name: null` 或只含空白的字符串可恢复默认显示。季号仍决定排列顺序，整剧和单集保持原有发布状态。

### 为已发布电影更换海报

1. 用 `search_movies` 查找电影，核对 UUID、当前版本和海报槽位。整剧可用 `search_series` 查找，再用 `get_series_structure` 核对。用 `validate_poster` 检查用户提供、位于允许目录内的本地绝对路径。
2. 确认电影将下线后，调用 `transition_content_lifecycle`，传入 `content_type: "movie"`、`content_id`、当前 `version`、`target_status: "draft"` 和 `confirmed: true`。已发布内容会先归档再转草稿，返回 `previous_status`、`transitioned_through`、最终 `status` 和 `version`。转草稿不会自动更换海报或重新发布。
3. 单独确认补传或永久替换后，调用 `set_content_poster`，传入 `content_type`、`content_id`、刚返回的 `version`、已验证的 `path` 和 `confirmed: true`。结果中的 `action` 为 `added` 或 `replaced`，同时返回 `media_id`、格式、字节数和新的内容版本。
4. 需要重新上线时，再确认以新版本调用 `transition_content_lifecycle`，将 `target_status` 设为 `"published"`。发布电影或单集需要有效视频，发布整剧须先发布至少一个单集。单集调用传 `content_type: "episode"`，`content_id` 填单集 UUID，并提供 `series_id` 和 `season_id`。结果另含 `series_version`，供独立确认发布父剧时使用。

目标状态还可设为 `"archived"`。当前状态与目标相同时，工具核对版本后直接返回。草稿不能直接归档。遇到 `partial_transition` 时，`last_confirmed_status` 表示最后确认成功的状态。可见性或生命周期写入的回执存疑时，工具按原 UUID 只读回查一次，并停止后续写入。用 `current_status` 或 `current_visibility` 和 `current_version` 查看最新快照，单集还返回父版本。回查失败时最新值为 `null`，最近已确认的版本在 `last_confirmed_version`。即使读到目标值，`commit_status: "unknown"` 仍表示本次写入的归属未确定。第二步被明确拒绝时，`partial_transition` 同时提供拒绝码和该步的 `not_committed` 状态。请按实际快照决定并独立确认后续操作。海报写入结果存疑时核对新旧海报 ID 和版本，再决定是否重新上传。

### 永久删除电影、整剧、季或单集

**永久删除没有回收站。** 更新后端后，现有 MCP 凭据也会获得这四类内容的删除权限。HTTP 模式下客户端无需令牌，请仅允许可信调用者访问。名称和版本确认用于防止误操作，不能替代访问控制。

1. 用 `search_movies`、`search_series` 或 `get_series_structure` 定位目标。首次调用 `delete_content` 只传目标，`content_type` 可为 `movie`、`series`、`season` 或 `episode`，`content_id` 填要删除的对象 UUID。删季另传 `series_id`，删单集另传 `series_id` 和 `season_id`。
2. 预览返回 `deleted=false`。展示目标及所属层级、名称、版本、季数、集数、媒体数和自动转草稿的数量 `draft_count`。整剧会连同所有季和单集一起删除。删除季只会自动转换该季已发布的单集。删除季或单集保留父剧的生命周期。
3. 用户明确确认永久删除后，再用同一目标调用该工具，追加 `confirmed=true`、与预览 `name` 完全一致的 `confirmation_name` 和预览的 `version`。季使用父剧版本，单集使用自身版本。已发布目标先归档再转草稿，草稿和归档可直接删除。成功时 `deleted=true`，`deleted_media_count` 给出实际清理的媒体数量。上传前的本地源文件保留。

下线与删除分步提交。失败后检查 `stage` 和已转草稿的 `drafted_ids`，归档成功后转草稿失败还会返回 `partial_transition`。遇到版本冲突须重新预览和确认。删除阶段的 `commit_status` 为 `unknown` 时先核查内容与媒体，切勿自动重试。若返回 `media_delete_finalization_failed`，数据库已提交删除，需检查存储和媒体清理结果。

### 修改访问范围和查找缺视频条目

修改范围时先查明目标和版本，确认后调用 `set_content_visibility`，传入 `content_type`（`movie` 或 `series`）、`content_id`、`version`、`visibility`（`public` 或 `private`）及 `confirmed: true`。结果返回最终范围和版本。相同范围保留当前版本，切换范围会立即影响已发布内容的匿名可见性。

`list_missing_videos` 为只读查询。`content_type: "movie"` 列出缺视频的电影，`content_type: "series"` 列出已有的缺视频单集及其剧、季、集标识。空剧集没有单集条目。可选 `page` 默认为 1，每页 20 条，返回 `items`、`page`、`size` 和 `total`。选择条目后，可按返回的标识和版本另行确认上传。

### 上传前检查媒体卷

调用 `get_system_overview` 时传空对象 `{}`，即可读取管理员概览的同一份快照。查看 `sampled_at` 和 `volumes[0]` 的可用空间、预留空间、可写空间及 `accepts_uploads`。备份状态 `unverifiable` 表示服务无法核实备份。容量采样失败时容量字段为 `null`，告警会给出原因。

电影和单集的四个上传与替换工具在核对本地文件后、查询目标前，按“新文件大小 + 10 GiB 预留”检查卷 0 的可用量。等于门槛可以继续。替换时按整个新文件计算，旧视频仍占空间。MCP 与管理前端都会通过 `X-Media-Byte-Size` 声明文件自身的字节数。服务端在媒体变更锁内复核实际容量，并在流式写入时核对声明和实际字节数。预检通过后仍可能遇到其他上传占用空间。

- `storage_space_low` 表示空间不足。按返回的字节数及缺口释放空间。服务端返回 HTTP 507 且缺少容量数字时，重新调用 `get_system_overview` 查看卷 0 的可用量和预留量。
- `storage_capacity_unavailable` 表示容量暂不可读。恢复采样后再上传。
- `declared_size_invalid` 或 `declared_size_mismatch` 表示声明无效或与实收大小不符。重新检查本地文件及客户端版本后再试。
- 上传失败时普通源文件保留，转换生成的视频按返回提示保留供重试。结果未知时先检查目标版本及视频槽位。

## 检查与故障排查

在 Ubuntu 的服务目录运行 `docker compose ps` 和 `docker compose logs --tail 30` 检查容器。从局域网客户端省略令牌调用 `tools/list` 应成功。连接失败时检查局域网连通性和 Ubuntu 监听端口；工具能列出但网站查询提示认证失败时，核对服务目录中的网站凭据和后端的 `MCP_API_KEY_SHA256`。文件校验失败时，确认素材位于 Ubuntu 的 `movie_tmp` 中，且容器用户有权限读取。

## 入库要求

MCP 创建的新电影和电视剧默认公开，也可在入库计划中明确选择私密。新内容仍为草稿，选择公开也要等到发布后才能在公开站访问。创建前必须由你指定并验证本地海报路径；没有海报不能创建，Codex 不得联网下载海报。元数据要求如下：

- 电影：名称、年份、非空简介、至少一个题材、海报和整数分钟时长。
- 电视剧：名称、年份、非空简介、至少一个题材和海报。
- 单集：季号、集号、非空单集名称，以及由 FFprobe 探测的秒数时长；创建和修改时自动按分钟四舍五入，最少 `1` 分钟。

通用视频探测和转换工具保留精确秒数；电影入库计划和电影专属工具显示并提交四舍五入后的整数分钟，不足一分钟的正时长按 `1` 分钟处理。例如 `10176.1` 秒显示并提交为 `170` 分钟。单集创建和修改工具仍接收整数秒 `duration_seconds`，但会自动按同一规则取整，再以整分钟对应的秒数写入后端。例如 `3584` 秒保存为 `3600` 秒（`60` 分钟）。只修改名称或集号时不会改写原时长；查询旧内容也不会自动改写数据。时长只以本地视频的 FFprobe 结果为准。

你未提供名称、年份、简介、题材或单集名称时，Codex 必须联网查询可靠来源。优先使用制片方、发行方或流媒体官方页面，信息不足时参考可信影视资料库，并为每个联网补全字段展示来源链接。简介根据来源事实写成简洁中文摘要；你已提供的字段不会被联网结果静默覆盖。可靠来源冲突或信息不足时，Codex 会停止并询问你选择或补充，不得虚构。单集名称可根据剧名、季号和集号查询；海报仍由你指定本地路径，访问范围采用你的选择或默认公开。

联网题材会先映射到现有题材，缺少的题材列入完整入库计划，确认后再单独创建。搜索结果不会按近似名称自动合并；出现多个同名候选时必须由你明确选择。已有内容只按最新版本更新，遇到 `409` 版本冲突时应重新查询并重新确认，不能自动覆盖并发修改。

## 上传、转换与发布

- **首次上传**：用户明确指定草稿和本地视频路径后，Codex 告知用户会检查音轨，直接调用电影或单集上传工具。MCP 会统一不兼容的多音轨，校验转换结果及上传容量，再发送副本。可直接使用的文件会按原样上传。
- **入库和替换**：创建内容及替换已有视频前，先核对完整计划和当前版本，再取得对应确认。使用独立的替换工具，已确认的替换可顺带自动转换音轨。
- **独立转换和发布**：主动调用 `convert_video` 或发布草稿时，各自取得明确确认。图像字幕等暂不支持的输入会报告原因，供用户处理。

客户端支持工具进度时会收到转换启动和完成通知。上传结果中的 `audio_normalized` 标明本次是否转换了多音轨。收到并校验网站回执后，MCP 会尝试清理生成副本；上传结果不确定时保留副本供核对。原始视频保留。

上传完成后禁止自动发布。部分步骤失败后，Codex 会保留已确认的成功结果，重新查询并规划失败步骤，避免重复创建；已经创建的草稿和已经成功上传的媒体不会因后续发布失败而回滚。

## 密钥轮换与卸载

轮换时重新生成独立原始密钥，将其保存到权限为 `0600` 的凭据文件，计算 SHA-256 摘要并更新部署端 `MCP_API_KEY_SHA256`。重启 Movie Harbor 后再重启 Codex 中的 MCP 服务；旧密钥会立即失效。轮换期间不要把原始密钥打印到终端历史或发送到对话。

只移除 Codex 注册时执行：

```bash
codex mcp remove movie-harbor
```

这不会删除 Movie Harbor 数据，也不会撤销后端摘要。确认不再需要后，可人工删除本机 MCP 配置目录，并从部署环境移除 `MCP_API_KEY_SHA256` 后自行重启 Movie Harbor。
