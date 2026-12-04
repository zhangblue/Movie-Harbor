# SSA 字幕实现计划

规格见 [SSA 字幕设计](../specs/2026-12-04-ssa-subtitles-design.md)。

1. 先用上传集成测试覆盖有效 SSA、伪造文件与已有字幕保留。沿用现有媒体种类，存储键扩展为 `subtitle/<shard>/<id>.ssa`，落库 MIME 为 `text/x-ssa`，更新代理、下载和文件清理边界。复用原有数据库结构。
2. 先验证后台和 MCP 对 SSA 的选择、发送和读取。沿用草稿、版本校验与重试策略，保持 WebVTT 可用。
3. 先测试默认渲染、开关、切集清理与失败隔离。公开站按受控字幕 URL 的扩展名选择原生轨道或 JASSUB。JASSUB 使用站内 Worker、WASM 和已打包字体。
4. 用真实 PostgreSQL、前端和 MCP 工作区测试，以及隔离 Compose 和 Chromium 检查上传、鉴权、成功渲染和已有 WebVTT 回归。
