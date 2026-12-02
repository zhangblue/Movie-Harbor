import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

// 使用真实 Playwright 收集器验证运行目录在读取前被跳过，不能仅过滤其中的测试文件。
test("Playwright discovery skips inaccessible generated media directories", t => {
  const root = mkdtempSync(join(tmpdir(), "mh-discovery-"));
  const testDir = join(root, "e2e");
  const denied = join(testDir, ".generated", "media");
  mkdirSync(denied, { recursive: true });
  // 即使 Linux 容器把媒体目录交给其他 UID，宿主测试收集也不应进入该目录。
  chmodSync(denied, 0o000);
  t.after(() => { chmodSync(denied, 0o700); rmSync(root, { recursive: true, force: true }); });
  const require = createRequire(import.meta.url);
  const playwright = require.resolve("@playwright/test");
  const ignore = new URL("./e2e/.gitignore", import.meta.url);
  writeFileSync(join(testDir, ".gitignore"), existsSync(ignore) ? readFileSync(ignore) : "");
  // 复用项目真实配置，唯独替换测试目录和项目以隔离本例数据。
  const config = join(root, "playwright.config.ts");
  const projectConfig = fileURLToPath(new URL("../playwright.config.ts", import.meta.url));
  writeFileSync(config, `import config from ${JSON.stringify(projectConfig)};\nexport default { ...config, testDir: ${JSON.stringify(testDir)}, projects: [{ name: "discovery", testMatch: /\\.spec\\.ts$/ }] };\n`);
  writeFileSync(join(testDir, "visible.spec.ts"), `import { test } from ${JSON.stringify(playwright)};\n// 收集器应找到这个正常用例。\ntest("visible sentinel", () => {});\n`);
  // 正常收集不需要启动浏览器或应用，只需明确列出正常用例并避开不可读目录。
  const result = spawnSync(process.execPath, [require.resolve("@playwright/test/cli"), "test", "--config", config, "--list"], { encoding: "utf8", timeout: 30000 });
  assert.equal(result.error, undefined);
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /visible sentinel/);
  assert.doesNotMatch(result.stdout + result.stderr, /EACCES|permission denied/);
});
