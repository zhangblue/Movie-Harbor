import assert from "node:assert/strict";
import { chmodSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { createE2ERun } from "./e2e/run-safety.mjs";
import { createMediaInspector } from "./e2e/media-inspection.mjs";

// 通过真实隔离运行描述和禁止宿主读取的目录，验证观察器只使用只读容器。
test("media inspection uses a bounded read-only container instead of traversing host data", t => {
  const workspaceRoot = mkdtempSync(join(tmpdir(), "mh-media-observer-"));
  const generatedRoot = join(workspaceRoot, "tests/e2e/.generated"); mkdirSync(generatedRoot, { recursive: true });
  const run = createE2ERun({ workspaceRoot, generatedRoot, runId: "a".repeat(32), ownerToken: "test-owner" });
  chmodSync(run.mediaDir, 0o000);
  t.after(() => { chmodSync(run.mediaDir, 0o700); rmSync(workspaceRoot, { recursive: true, force: true }); });
  const path = "/media/video/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.mp4";
  const subtitle = "/media/subtitle/bb/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.vtt";
  const styledSubtitle = "/media/subtitle/cc/cccccccccccccccccccccccccccccccc.ass";
  const calls = [];
  const inspector = createMediaInspector({ workspaceRoot, runDir: run.runDir, mediaDir: run.mediaDir }, (command, args, options) => {
    calls.push({ command, args, options });
    return args.includes("stat") ? "42\n" : args.includes("/media/.incoming") ? "/media/.incoming/temp.part\0" : [path, subtitle, styledSubtitle].join("\0") + "\0";
  });
  const files = inspector.snapshot();
  assert.deepEqual([...files], [subtitle, styledSubtitle, path].map(file => join(run.mediaDir, file.slice(7))));
  assert.equal(inspector.size(path), 42);
  assert.equal(inspector.size(subtitle), 42);
  assert.deepEqual(inspector.incoming(), ["temp.part"]);
  for (const { command, args, options } of calls) {
    assert.equal(command, "docker");
    assert.ok(args.includes("--read-only")); assert.ok(args.includes("10001:10001"));
    assert.ok(args.includes("none")); assert.ok(args.includes(`type=bind,source=${run.mediaDir},target=/media,readonly`));
    assert.equal(options.timeout, 30000);
  }
  assert.throws(() => inspector.size("/etc/passwd"), /受控媒体/);
  assert.throws(() => inspector.size("/media/video/../secret"), /受控媒体/);
  assert.throws(() => inspector.size(subtitle.replace(".vtt", ".mp4")), /受控媒体/);
  assert.equal(calls.length, 4);
  assert.throws(() => createMediaInspector({ workspaceRoot, runDir: run.runDir, mediaDir: workspaceRoot }), /隔离媒体/);
});
