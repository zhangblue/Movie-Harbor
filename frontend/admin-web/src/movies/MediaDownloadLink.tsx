// 视频或字幕编辑区的下载入口，只有服务端的同源受控媒体路径可用于生成下载地址。
export function MediaDownloadLink({ url, kind }: { url: string; kind: "video" | "subtitle" }) {
  const match = /^\/media\/(video|subtitle)\/([0-9a-f]{2})\/\2[0-9a-f]{30}\.(mp4|webm|ogv|vtt|ssa|ass)$/.exec(url);
  if (match?.[0] !== url || match[1] !== kind) return null;
  // 仅为对应媒体种类的扩展名生成下载地址，字幕和视频使用不同的存储键。
  const subtitleExtension = match[3] === "vtt" || match[3] === "ssa" || match[3] === "ass";
  if (subtitleExtension !== (kind === "subtitle")) return null;
  // 使用现有受控键访问管理员下载路由，由服务端验证会话、归属并提供原文件名。
  const href = `/media/download/${url.slice("/media/".length)}`;
  return <a className="editor-media-download" href={href}>{kind === "video" ? "下载视频" : "下载字幕"}</a>;
}
