import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { resolve } from "node:path";
import { buildBindCleanupPlan, buildE2EEnvironment, cleanupE2ERun, createE2ERun } from "./run-safety.mjs";

const root = resolve(import.meta.dirname, "../..");
const generated = resolve(import.meta.dirname, ".generated");
const runId = randomUUID().replaceAll("-", "");
// 每次运行都使用独立项目和目录，避免 Compose 与现有数据或并行测试互相影响。
const isolatedRun = createE2ERun({
  workspaceRoot: root,
  generatedRoot: generated,
  runId,
  ownerToken: randomUUID(),
  projectPrefix: process.env.E2E_COMPOSE_PROJECT ?? "mh-task15-e2e",
});
const project = isolatedRun.project;
const port = process.env.E2E_PORT ?? "18080";
const initialPassword = "task15-initial-password";
const changedPassword = "task15-changed-password";
const envFile = resolve(isolatedRun.runDir, "e2e.env");
const mcpConfigDir = resolve(isolatedRun.runDir, "mcp-config");
const mcpConfig = resolve(mcpConfigDir, "config.env");
const mcpCredentials = resolve(mcpConfigDir, "credentials.env");
const mcpGenerated = resolve(isolatedRun.runDir, "mcp-generated");
const mcpKey = `mhmcp_${randomBytes(32).toString("hex")}`;
const mcpDigest = createHash("sha256").update(mcpKey).digest("hex");
const compose = ["compose", "-p", project, "--env-file", envFile, "-f", "docker-compose.yml"];
// E2E 使用可预测的本地助手行为，不继承宿主的模型密钥。
const runEnvironment = { ...buildE2EEnvironment(process.env, isolatedRun), DEEPSEEK_API_KEY: "" };
// 所有子进程继承隔离目录，命令失败时立即中止当前测试阶段。
const run = (command, args, options = {}) => execFileSync(command, args, {
  cwd: root,
  stdio: "inherit",
  env: runEnvironment,
  ...options,
});

// 启动隔离 Compose 前检查本地端口，避免与已有服务冲突。
async function assertPortAvailable() {
  // 监听回环地址确认端口可用后立即关闭，防止测试连接到其他服务。
  await new Promise((accept, reject) => {
    const server = createServer();
    // 端口占用时附带原因拒绝启动，避免误操作已有实例。
    server.once("error", (error) => reject(new Error(`E2E port ${port} is unavailable`, { cause: error })));
    // 端口监听成功即关闭临时服务，释放端口供随后启动的 Compose 使用。
    server.listen(Number(port), "127.0.0.1", () => server.close(accept));
  });
}

const testEnv = {
  ...runEnvironment,
  E2E_BASE_URL: `http://127.0.0.1:${port}`,
  E2E_RUN_DIR: isolatedRun.runDir,
  E2E_ADMIN_NAME: "task15-admin",
  E2E_ADMIN_PASSWORD: initialPassword,
  E2E_CHANGED_PASSWORD: changedPassword,
  E2E_MCP_CONFIG: mcpConfig,
  E2E_MCP_RAW_KEY: mcpKey,
};

let containerStartAttempted = false;
try {
  mkdirSync(mcpConfigDir, { mode: 0o700 });
  writeFileSync(mcpCredentials, `MOVIE_HARBOR_MCP_API_KEY=${mcpKey}\n`, { mode: 0o600 });
  writeFileSync(mcpConfig, [
    `MOVIE_HARBOR_BASE_URL=http://127.0.0.1:${port}/`,
    `MOVIE_HARBOR_MCP_CREDENTIALS=${mcpCredentials}`,
    `MOVIE_HARBOR_MCP_ALLOWED_ROOTS_JSON=${JSON.stringify([isolatedRun.runDir])}`,
    `MOVIE_HARBOR_MCP_GENERATED_ROOT=${mcpGenerated}`,
    "MOVIE_HARBOR_MCP_REQUEST_TIMEOUT_MS=1800000",
    "",
  ].join("\n"), { mode: 0o600 });
  writeFileSync(envFile, [
    `APP_PORT=${port}`,
    `MEDIA_HOST_DIR=${isolatedRun.mediaDir}`,
    `DATABASE_HOST_DIR=${isolatedRun.databaseDir}`,
    "POSTGRES_DB=movie_harbor",
    "POSTGRES_USER=movie_harbor",
    "POSTGRES_PASSWORD=task15-P@ss:/?%word",
    "ADMIN_NAME=task15-admin",
    `ADMIN_INITIAL_PASSWORD=${initialPassword}`,
    `PUBLIC_ORIGIN=http://127.0.0.1:${port}`,
    "COOKIE_SECURE=false",
    "TRUST_PROXY_SECRET=task15-e2e-proxy-secret-at-least-32-bytes",
    "MAX_UPLOAD_BYTES=10485760",
    "VIDEO_MIME_ALLOWLIST=video/mp4,video/webm",
    `MCP_API_KEY_SHA256=${mcpDigest}`,
    "",
  ].join("\n"), { mode: 0o600 });

  writeFileSync(resolve(isolatedRun.runDir, "mcp-poster.png"), Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
    "base64",
  ), { mode: 0o600 });

  // 在隔离目录生成浏览器可播放的小视频；生成失败时不启动服务。
  const ffmpeg = spawnSync("ffmpeg", [
    "-loglevel", "error", "-f", "lavfi", "-i", "color=c=navy:s=32x32:d=0.4",
    "-an", "-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p",
    "-movflags", "+faststart", "-y", resolve(isolatedRun.runDir, "sample.mp4"),
  ], { cwd: root, stdio: "inherit", env: runEnvironment });
  if (ffmpeg.error?.code === "ENOENT") throw new Error("ffmpeg is required to generate the tiny browser-playable E2E fixture");
  if (ffmpeg.status !== 0) throw new Error(`ffmpeg fixture generation failed with exit code ${ffmpeg.status}`);
  // 两条无声但语言不同的 AAC 流，用于验证真实音轨切换且测试无音频输出。
  run("ffmpeg", [
    "-loglevel", "error", "-f", "lavfi", "-i", "color=c=navy:s=64x64",
    "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo",
    "-f", "lavfi", "-i", "anullsrc=r=48000:cl=mono",
    "-map", "0:v", "-map", "1:a", "-map", "2:a", "-t", "13",
    "-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g", "50",
    "-c:a", "aac", "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=zho",
    "-movflags", "+faststart", "-y", resolve(isolatedRun.runDir, "multitrack.mp4"),
  ]);
  // 从无声双轨样本保留其中一轨，同时写入 MP4 轨道名称。
  run("ffmpeg", [
    "-loglevel", "error", "-i", resolve(isolatedRun.runDir, "multitrack.mp4"),
    "-map", "0:v:0", "-map", "0:a:0", "-c", "copy", "-metadata:s:a:0", "handler_name=English Commentary",
    "-movflags", "+faststart", "-y", resolve(isolatedRun.runDir, "single-audio.mp4"),
  ]);
  const incompatible = spawnSync("ffmpeg", [
    "-loglevel", "error", "-f", "lavfi", "-i", "color=c=teal:s=32x32:d=0.4",
    "-an", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-y",
    resolve(isolatedRun.runDir, "mcp-incompatible.mkv"),
  ], { cwd: root, stdio: "inherit", env: runEnvironment });
  if (incompatible.error?.code === "ENOENT") throw new Error("ffmpeg is required to generate the incompatible MCP E2E fixture");
  if (incompatible.status !== 0) throw new Error(`ffmpeg incompatible fixture generation failed with exit code ${incompatible.status}`);

  run("npm", ["run", "build:mcp"]);

  // 项目名带运行标识，因此清理和启动只作用于本次隔离的 Compose 项目。
  run("docker", [...compose, "down", "--volumes", "--remove-orphans"]);
  await assertPortAvailable();
  containerStartAttempted = true;
  run("docker", [...compose, "up", "-d", "--build", "--wait"]);
  run("docker", [...compose, "exec", "-T", "--user", "10001", "api", "sh", "-c", "printf private > /media/.incoming/e2e-private-sentinel"]);
  const requestedPlaywrightArgs = process.argv.slice(2);
  // 将隔离目录和凭据传给浏览器测试，确保上传和登录只访问本次实例。
  run("npx", ["playwright", "test", ...(requestedPlaywrightArgs.length ? requestedPlaywrightArgs : ["--project=admin"])], { env: testEnv });
  if (requestedPlaywrightArgs.length === 0) {
    run("docker", [...compose, "restart"]);
    run("docker", [...compose, "up", "-d", "--wait"]);
    run("npx", ["playwright", "test", "tests/e2e/persistence.spec.ts", "--project=persistence", "--no-deps"], { env: testEnv });
  }
} finally {
  if (process.env.E2E_KEEP === "1") {
    console.error(`E2E_KEEP=1: kept project ${project}, run directory ${isolatedRun.runDir}, media directory ${isolatedRun.mediaDir}, and database directory ${isolatedRun.databaseDir}`);
  } else if (!containerStartAttempted) {
    cleanupE2ERun(isolatedRun);
  } else {
    run("docker", [...compose, "stop"]);
    // 容器停止后才清理 bind 目录；计划会重新校验目录身份，失败则保留现场。
    const cleanupPlan = buildBindCleanupPlan(isolatedRun, {
      uid: process.getuid(),
      gid: process.getgid(),
    });
    try {
      run(cleanupPlan.command, cleanupPlan.args);
    } catch (error) {
      throw new Error(`E2E bind cleanup failed; preserved stopped project ${project} and run directory ${isolatedRun.runDir}`, { cause: error });
    }
    // 仅随本轮 Compose 项目删除自动命名的构建镜像，保留共享的基础镜像。
    run("docker", [...compose, "down", "--volumes", "--remove-orphans", "--rmi", "local"]);
    cleanupE2ERun(isolatedRun);
  }
}
