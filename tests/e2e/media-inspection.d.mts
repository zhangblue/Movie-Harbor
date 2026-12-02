// 描述只读媒体观察器创建时要求的隔离目录，供 Playwright 辅助函数使用。
export interface MediaInspectionDirectories { workspaceRoot: string; runDir: string; mediaDir: string }
// 描述容器观察器的三个窄读取能力，不提供任何写入命令。
export interface MediaInspector {
  // 上传、替换或删除前后读取普通媒体文件列表。
  snapshot(): Set<string>;
  // 导入后核对受控文件的真实大小。
  size(path: string): number;
  // 容量拒绝前后核对暂存条目。
  incoming(): string[];
}
// 初始化本轮隔离媒体观察器，后续读取均通过固定 UID 的只读容器执行。
export function createMediaInspector(directories: MediaInspectionDirectories): MediaInspector;
