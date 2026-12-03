import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const command = fileURLToPath(new URL("../tools/release-automation.sh", import.meta.url));
const workflow = new URL("../.github/workflows/release.yml", import.meta.url);
const jobs = ["前端、MCP 与工具契约", "Rust 与 PostgreSQL", "隔离 Compose 与浏览器验收"];

// 为每个用例建立独立 Git 仓库和 GitHub 接口替身，保留真实的标签解析与附件校验。
async function fixture(t) {
  const root = await mkdtemp(join(tmpdir(), "mh-release-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const run = (file, args, additions = {}) => spawnSync(file, args, {
    cwd: root, encoding: "utf8", env: { ...process.env, ...additions },
  });
  // 构造测试标签和主分支引用，避免访问开发者的 Git 目录或远端。
  const git = (...args) => {
    const result = run("git", args);
    assert.equal(result.status, 0, result.stderr);
    return result.stdout.trim();
  };
  git("init", "-q", "-b", "main");
  git("-c", "user.name=Release Test", "-c", "user.email=test@example.test", "commit", "--allow-empty", "-qm", "fixture");
  const sha = git("rev-parse", "HEAD");
  git("update-ref", "refs/remotes/origin/main", sha);
  git("tag", "v0.10");
  git("tag", "0.10");

  const log = join(root, "gh.jsonl");
  const state = join(root, "release.json");
  const endpoint = join(root, "gh.cjs");
  await writeFile(log, "");
  await writeFile(state, "null");
  await writeFile(join(root, "gh"), '#!/bin/sh\nexec "$TEST_NODE" "$TEST_ENDPOINT" "$@"\n', { mode: 0o755 });
  await writeFile(endpoint, String.raw`
const fs = require("node:fs");
const path = require("node:path");
const crypto = require("node:crypto");
const args = process.argv.slice(2);
const env = process.env;
fs.appendFileSync(env.TEST_LOG, JSON.stringify(args) + "\n");
const state = JSON.parse(fs.readFileSync(env.TEST_STATE, "utf8"));
const save = (value) => fs.writeFileSync(env.TEST_STATE, JSON.stringify(value));
const print = (value) => console.log(JSON.stringify(value));
if (args[0] === "run" && args[1] === "list") print([{ databaseId: 23, status: env.TEST_CI_STATUS || "completed" }]);
else if (args[0] === "run" && args[1] === "watch") process.exit(0);
else if (args[0] === "run" && args[1] === "view") print(JSON.parse(env.TEST_CI));
else if (args[0] === "api" && args[1].includes("releases?")) {
  if (fs.existsSync(env.TEST_STATE + ".pending")) {
    fs.unlinkSync(env.TEST_STATE + ".pending");
    print([[]]);
  } else print([state ? [state] : []]);
}
else if (args[0] === "release" && args[1] === "create") {
  if (!args.includes("--draft") || !args.includes("--verify-tag")) process.exit(17);
  const notes = args[args.indexOf("--notes-file") + 1];
  const body = fs.readFileSync(notes === "-" ? 0 : notes, "utf8");
  save({ id: 5, draft: true, tag_name: args[2], body, assets: [] });
  if (env.TEST_DELAY_DRAFT_LIST === "1") fs.writeFileSync(env.TEST_STATE + ".pending", "");
} else if (args[0] === "release" && args[1] === "upload") {
  if (!state?.draft || args.includes("--clobber")) process.exit(18);
  const assets = args.slice(3).map((file) => ({
    name: path.basename(file), state: "uploaded", digest: "sha256:" + crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex"),
  }));
  if (env.TEST_CORRUPT_UPLOAD === "1") assets[0].digest = "sha256:corrupt";
  if (assets.some((asset) => state.assets.some((existing) => existing.name === asset.name))) process.exit(20);
  save({ ...state, assets: [...state.assets, ...assets] });
} else if (args[0] === "api" && args[1].endsWith("/releases/5")) print(state);
else process.exit(19);
`);
  const artifacts = join(root, "artifacts");
  await mkdir(artifacts);
  for (const arch of ["amd64", "arm64"]) {
    const name = `movie-harbor-offline-linux-${arch}-0.10.tar.gz`;
    const content = Buffer.from(`archive for ${arch}`);
    await writeFile(join(artifacts, name), content);
    await writeFile(join(artifacts, `${name}.sha256`), `${createHash("sha256").update(content).digest("hex")}  ${name}\n`);
  }
  const ci = { event: "push", headBranch: "main", headSha: sha, status: "completed", conclusion: "success",
    jobs: jobs.map((name) => ({ name, conclusion: "success", status: "completed" })) };
  // 运行真实发布脚本，仅把对 GitHub 的请求交给可验证的本地替身。
  const release = (args, options = {}) => run("bash", [command, ...args], {
    PATH: `${root}:${process.env.PATH}`, GH_REPO: "owner/repo", TEST_NODE: process.execPath,
    TEST_ENDPOINT: endpoint, TEST_LOG: log, TEST_STATE: state, TEST_CI: JSON.stringify(ci), ...options,
  });
  return { artifacts, ci, git, release, root, sha, state, log };
}

// 标签推送和手动补打包共用校验门槛，发布任务需要两个架构的全部成功结果。
test("workflow gates both architecture builds and draft upload", async () => {
  const yaml = await readFile(workflow, "utf8");
  assert.match(yaml, /push:\s+tags:\s*\["v\*"\]/);
  assert.match(yaml, /workflow_dispatch:\s+inputs:\s+tag:/);
  assert.match(yaml, /github\.ref == 'refs\/heads\/main'/);
  assert.match(yaml, /build:\s+needs: check/);
  assert.match(yaml, /platform: linux\/amd64\s+runner: ubuntu-24\.04/);
  assert.match(yaml, /platform: linux\/arm64\s+runner: ubuntu-24\.04-arm/);
  assert.match(yaml, /draft:\s+needs: \[check, build\]/);
  assert.equal([...yaml.matchAll(/contents: write/g)].length, 1);
  assert.match(yaml, /needs\.check\.outputs\.commit/);
});

// 只有已存在且属于 main 的 v 标签才能构建，推送事件也必须与标签提交一致。
test("resolves an existing v tag on main and rejects other refs", async (t) => {
  const f = await fixture(t);
  const ready = f.release(["check", "v0.10", f.sha]);
  assert.equal(ready.status, 0, ready.stderr);
  assert.match(ready.stdout, new RegExp(`commit=${f.sha}`));
  assert.match(ready.stdout, /version=0\.10/);
  for (const tag of ["0.10", "main", "v-missing", "vmissing", "v../bad"]) assert.notEqual(f.release(["check", tag]).status, 0);
  assert.notEqual(f.release(["check", "v0.10", "0000000000000000000000000000000000000000"]).status, 0);
  f.git("-c", "user.name=Release Test", "-c", "user.email=test@example.test", "commit", "--allow-empty", "-qm", "unmerged");
  f.git("tag", "vunmerged");
  assert.notEqual(f.release(["check", "vunmerged"]).status, 0);
});

// 排队要等待，失败、跳过、缺失任务或其他提交的 CI 都不能为构建放行。
test("waits for queued CI and requires the matching successful main jobs", async (t) => {
  const f = await fixture(t);
  assert.equal(f.release(["check", "v0.10"], { TEST_CI_STATUS: "queued" }).status, 0);
  const requests = (await readFile(f.log, "utf8")).trim().split("\n").map(JSON.parse);
  assert.ok(requests.some((args) => args[1] === "watch" && args.includes("--exit-status")));
  for (const ci of [
    { ...f.ci, conclusion: "failure" }, { ...f.ci, headSha: "other" }, { ...f.ci, event: "pull_request" },
    { ...f.ci, jobs: f.ci.jobs.slice(1) }, { ...f.ci, jobs: f.ci.jobs.map((job) => ({ ...job, conclusion: "skipped" })) },
  ]) assert.notEqual(f.release(["check", "v0.10"], { TEST_CI: JSON.stringify(ci) }).status, 0);
});

// 只有两份校验通过的包才能创建草稿，且重复运行要保留人工编辑的正文。
test("uploads and verifies four assets while preserving draft notes", async (t) => {
  const f = await fixture(t);
  const result = f.release(["draft", "v0.10", f.sha, f.artifacts]);
  assert.equal(result.status, 0, result.stderr);
  const draft = JSON.parse(await readFile(f.state, "utf8"));
  assert.equal(draft.draft, true);
  assert.equal(draft.assets.length, 4);
  const links = draft.body.match(/https:\/\/github\.com\/owner\/repo\/releases\/download\/v0\.10\/[^)]+/g);
  assert.equal(new Set(links).size, 4);
  await writeFile(f.state, JSON.stringify({ ...draft, assets: draft.assets.slice(0, 1), body: "人工编辑的发布说明" }));
  assert.equal(f.release(["draft", "v0.10", f.sha, f.artifacts]).status, 0);
  const restored = JSON.parse(await readFile(f.state, "utf8"));
  assert.equal(restored.body, "人工编辑的发布说明");
  assert.equal(restored.assets.length, 4);
  const repeated = f.release(["draft", "v0.10", f.sha, f.artifacts]);
  assert.equal(repeated.status, 0, repeated.stderr);
});

// 阻止缺件、内容校验错误、误改正式 Release 和远端资产摘要不一致。
test("rejects incomplete packages, published releases and mismatched uploaded digests", async (t) => {
  const f = await fixture(t);
  const args = ["draft", "v0.10", f.sha, f.artifacts];
  const checksum = join(f.artifacts, "movie-harbor-offline-linux-arm64-0.10.tar.gz.sha256");
  const correct = await readFile(checksum, "utf8");
  await rm(checksum);
  assert.notEqual(f.release(args).status, 0);
  await writeFile(checksum, "wrong digest\n");
  assert.notEqual(f.release(args).status, 0);
  assert.equal(await readFile(f.log, "utf8"), "");
  await writeFile(checksum, correct);
  await writeFile(f.state, JSON.stringify({ id: 5, draft: false, tag_name: "v0.10" }));
  assert.notEqual(f.release(args).status, 0);
  assert.equal(JSON.parse(await readFile(f.state, "utf8")).draft, false);
  await writeFile(f.state, "null");
  assert.notEqual(f.release(args, { TEST_CORRUPT_UPLOAD: "1" }).status, 0);
  assert.notEqual(f.release(args).status, 0);
});

// 草稿创建成功后可能晚于列表同步，短暂缺失时等待原草稿出现再上传。
test("waits for a newly created draft to become visible without creating it twice", async (t) => {
  const f = await fixture(t);
  const result = f.release(["draft", "v0.10", f.sha, f.artifacts], { TEST_DELAY_DRAFT_LIST: "1" });
  assert.equal(result.status, 0, result.stderr);
  const requests = (await readFile(f.log, "utf8")).trim().split("\n").map(JSON.parse);
  assert.equal(requests.filter(([group, verb]) => group === "release" && verb === "create").length, 1);
  assert.equal(JSON.parse(await readFile(f.state, "utf8")).assets.length, 4);
});
