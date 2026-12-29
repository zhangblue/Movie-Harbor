import { execFileSync } from "node:child_process";
import { readFileSync, realpathSync } from "node:fs";
import { basename, join, resolve } from "node:path";

// 为本轮测试创建只读媒体观察器，不要求宿主账号读取 API 专属的 0700 目录。
export function createMediaInspector({ workspaceRoot, runDir, mediaDir }, execute = execFileSync) {
  const root = realpathSync(workspaceRoot);
  const directory = realpathSync(runDir);
  const runId = basename(directory);
  const expected = resolve(root, "tests/e2e/.generated/runs", runId);
  const owner = JSON.parse(readFileSync(join(directory, ".movie-harbor-e2e-owner"), "utf8"));
  if (!/^[a-f0-9]{32}$/.test(runId) || directory !== expected || owner.runId !== runId || !owner.ownerToken
    || realpathSync(mediaDir) !== join(directory, "media")) throw new Error("媒体观察只允许本轮隔离媒体目录");
  const prefix = ["run", "--rm", "--network", "none", "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
    "--user", "10001:10001", "--mount", `type=bind,source=${mediaDir},target=/media,readonly`, "alpine:3.22"];
  // 仅以 API 的固定 UID 在只读挂载上运行固定观察命令，权限错误必须让断言失败。
  const read = args => execute("docker", [...prefix, ...args], { encoding: "utf8", timeout: 30000 });
  // 只接受应用的规范媒体键，避免 stat 扩大为任意容器文件检查。
  function controlled(path) {
    if (/^\/media\/\.hls-v1\/video\/([a-f0-9]{2})\/\1[a-f0-9]{30}\.mp4\/master\.m3u8$/.test(path)) return path;
    const match = /^\/media\/(poster|video|subtitle)\/([a-f0-9]{2})\/\2[a-f0-9]{30}\.([a-z0-9]+)$/.exec(path);
    const extensions = { poster: ["jpg", "png", "webp"], video: ["mp4", "webm", "ogv"], subtitle: ["vtt", "ssa", "ass"] };
    if (!match || !extensions[match[1]].includes(match[3])) throw new Error("只允许受控媒体路径");
    return path;
  }
  return {
    // 上传或删除前后枚举非隐藏普通文件，并映射成测试原有的宿主路径表示。
    snapshot() {
      const paths = read(["find", "/media", "-name", ".*", "-prune", "-o", "-type", "f", "-print0"]).split("\0").filter(Boolean);
      return new Set(paths.sort().map(path => join(mediaDir, controlled(path).slice(7))));
    },
    // 导入完成后读取真实文件大小，不能把无权访问当作文件不存在。
    size(path) {
      const size = Number(read(["stat", "-c", "%s", "--", controlled(path)]).trim());
      if (!Number.isSafeInteger(size) || size < 0) throw new Error("媒体文件大小无效");
      return size;
    },
    // 容量拒绝前后核对暂存目录，只读取条目名称，不改变暂存文件。
    incoming() {
      return read(["find", "/media/.incoming", "-mindepth", "1", "-maxdepth", "1", "-print0"]).split("\0").filter(Boolean).map(path => basename(path)).sort();
    },
  };
}
