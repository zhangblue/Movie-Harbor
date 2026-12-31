import { defineConfig } from "@playwright/test";

const baseURL = process.env.E2E_BASE_URL ?? "http://127.0.0.1:18080";

// 固定单 worker 和项目依赖顺序，让跨阶段数据与服务重启测试按预期执行。
export default defineConfig({
  testDir: "tests/e2e",
  // 显式 testDir 默认不读取忽略规则；在目录遍历前跳过容器专属的媒体与数据库目录。
  respectGitIgnore: true,
  fullyParallel: false,
  workers: 1,
  timeout: 60_000,
  expect: { timeout: 10_000 },
  use: { baseURL, trace: "retain-on-failure" },
  projects: [
    { name: "mcp", testMatch: /mcp\.spec\.ts/ },
    { name: "public", testMatch: /public\.spec\.ts/ },
    { name: "series", testMatch: /series\.spec\.ts/, dependencies: ["public"] },
    { name: "export", testMatch: /export\.spec\.ts/, dependencies: ["series"] },
    { name: "import", testMatch: /import\.spec\.ts/, dependencies: ["export"] },
    { name: "playback", testMatch: /playback\.spec\.ts/, dependencies: ["import"] },
    { name: "pagination", testMatch: /pagination\.spec\.ts/, dependencies: ["playback"] },
    // 助手夹具使用初始管理员凭据，必须在后台改密用例前运行。
    { name: "site-agent-search", testMatch: /site-agent-search\.spec\.ts/, dependencies: ["pagination"] },
    { name: "admin", testMatch: /admin(?:-media-capacity)?\.spec\.ts/, dependencies: ["site-agent-search", "mcp"] },
    { name: "persistence", testMatch: /persistence\.spec\.ts/ },
  ],
});
