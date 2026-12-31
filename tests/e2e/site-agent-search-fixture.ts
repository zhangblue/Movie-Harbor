import { execFileSync } from "node:child_process";
import { realpathSync } from "node:fs";
import { verifyE2EPostgresFixtureTarget } from "./run-safety.mjs";

const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/;
const containerId = /^[a-f0-9]{64}$/;
const prompts = { start: "找三部两小时以内的科幻电影", refine: "只看 2020 年以后的" } as const;
const insertTurn = `
INSERT INTO agent_turn (viewer_id, prompt, reply, search_snapshot)
SELECT id, :'prompt', '已更新影片搜索。', :'snapshot'::jsonb
FROM viewer_user
WHERE id = :'viewer_id'::uuid AND username = 'agent-science-fiction-viewer'
AND NOT EXISTS (
  SELECT 1 FROM agent_turn WHERE viewer_id = :'viewer_id'::uuid AND prompt = :'prompt'
)
RETURNING id;
`;

// 使用与运行器相同的 Docker 上下文。只读取容器 ID、项目标签和挂载，不读取容器凭据。
function docker(args: string[], input?: string) {
  return execFileSync("docker", args, { encoding: "utf8", timeout: 15_000, input }).trim();
}

// 只为两条被替换的模型请求写入所属普通用户的专用 V1 轮次，供真实详情和恢复接口复核。
export function insertAgentSearchFixture(
  stage: keyof typeof prompts, viewerId: string, genreId: string, movieIds: readonly string[],
) {
  if ((stage !== "start" && stage !== "refine") || !uuid.test(viewerId) || !uuid.test(genreId) || movieIds.length !== 3
    || new Set(movieIds).size !== 3 || movieIds.some(id => !uuid.test(id))) {
    throw new Error("invalid agent search fixture stage or IDs");
  }
  const run = JSON.parse(process.env.E2E_RUN_OWNERSHIP ?? "null");
  if (run?.workspaceRoot !== realpathSync(process.cwd()) || run.project !== process.env.E2E_COMPOSE_PROJECT) {
    throw new Error("missing owned agent E2E project");
  }
  const id = docker([
    "container", "ls", "--quiet", "--no-trunc",
    "--filter", `label=com.docker.compose.project=${run.project}`,
    "--filter", "label=com.docker.compose.service=postgres",
  ]);
  // 只有唯一运行中的 PostgreSQL 容器可继续，并用其完整 ID 执行写入，避免名称变更选错服务。
  if (!containerId.test(id)) throw new Error("expected one E2E PostgreSQL container");
  const target = JSON.parse(docker([
    "container", "inspect", "--format",
    '{"id":{{json .Id}},"labels":{{json .Config.Labels}},"mounts":{{json .Mounts}}}', id,
  ]));
  if (verifyE2EPostgresFixtureTarget(run, process.env, target) !== id) {
    throw new Error("E2E PostgreSQL container identity changed");
  }

  const refined = stage === "refine";
  const refs = (refined ? movieIds.slice(0, 2) : movieIds).map(movie => ({ movie }));
  const snapshot = {
    version: 1, page: 1, total: refs.length, refs,
    criteria: {
      kind: "movie", keyword: null, genres: [{ id: genreId, name: "科幻" }], genre_match: "any",
      year_min: refined ? 2021 : null, year_max: null, min_duration_minutes: null,
      max_duration_minutes: 120, visibility: "all", sort: "recent", size: 3,
    },
  };
  // 固定容器内的 socket、数据库和角色，变量仅作 SQL 字面值插入。
  const result = docker([
    "exec", "-i", id, "psql", "-X", "-w", "-qAt", "--set=ON_ERROR_STOP=1",
    "--host=/var/run/postgresql", "--dbname=movie_harbor", "--username=movie_harbor",
    `--set=viewer_id=${viewerId}`, `--set=prompt=${prompts[stage]}`, `--set=snapshot=${JSON.stringify(snapshot)}`,
  ], insertTurn);
  if (!/^[1-9][0-9]*$/.test(result)) throw new Error("expected one persisted E2E agent search turn");
  return result;
}
