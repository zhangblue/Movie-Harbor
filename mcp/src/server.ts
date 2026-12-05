import { ToolRegistry } from './tool-workflow.js';
import { pathToFileURL } from 'node:url';
import { McpServer } from '@modelcontextprotocol/server';
import { serveStdio } from '@modelcontextprotocol/server/stdio';
import { loadConfig, type McpConfig } from './config.js';
import { createMovieHarborClient, type MovieHarborClient } from './services/movie-harbor-client.js';
import { registerAdminQueryTools } from './tools/admin-query.js';
import { registerCatalogTools } from './tools/catalog.js';
import { registerContentMaintenanceTools } from './tools/content-maintenance.js';
import { registerGenreTools } from './tools/genres.js';
import { registerLocalMediaTools, type LocalMediaDependencies } from './tools/local-media.js';
import { registerMovieTools } from './tools/movies.js';
import { registerPosterTools } from './tools/posters.js';
import { registerSeriesTools } from './tools/series.js';
import { registerSynopsisTools } from './tools/synopsis.js';
import { registerUploadTools } from './tools/uploads.js';

// 描述服务启动时组装的客户端与本地媒体依赖。
export interface Services extends LocalMediaDependencies { client: MovieHarborClient }

// 启动时根据配置组装服务依赖。
export function createServices(config: McpConfig): Services {
  return { config, credentialDirectory:config.credentialDirectory, client:createMovieHarborClient(config) };
}

const instructions = [
  '这是 Movie Harbor 本机原子入库服务。海报必须由用户提供并验证；不得联网下载海报。',
  '用户未提供名称、年份、简介、题材或单集名称时，Codex 必须联网查询可靠来源；冲突时让用户选择，不得虚构。',
  '创建内容和上传视频前必须展示完整入库计划、联网字段来源、文件路径、电影和单集整数分钟、访问范围、转换与替换动作。',
  '单集创建和更新仍接收整数秒，写入时自动按分钟四舍五入，最少 1 分钟；通用视频探测和转换保留秒数。',
  '创建内容时访问范围未指定则默认公开；公开草稿在发布前仍不可访问。',
  '只有用户明确确认完整入库计划后，才可向创建内容和视频上传工具传 confirmed=true。计划、文件、版本或转换结果变化会使确认失效。',
  '转换确认、入库确认、发布确认相互独立。上传完成后禁止自动发布。',
  '目标已有视频时必须明确展示替换；电视剧先发布单集；只有用户在发布确认中明确选中父剧集，才允许同步发布父剧集。',
  '独立修改访问范围或转换生命周期前，须说明目标、当前版本与影响并取得明确确认。',
  '单独确认发布一项内容、归档或转草稿时，使用 transition_content_lifecycle。批量发布用 batch_publish_content，先展示清单中的目标、版本和访问范围，再取得一次独立发布确认；按逐项结果汇报。写入结果待确认时先重新查询。',
  '季名称可在 create_season 中指定，也可先读取 get_series_structure，再对用户确认的季调用 set_season_name；传 null 恢复默认。',
  '用户明确要求向指定电影或单集上传指定字幕，且目标、文件及首次上传或替换意图明确时，可直接以 confirmed=true 调用对应字幕工具。该确认包含必要的归档和转草稿。目标已发布时说明会暂时下线，无须为转换另行提问。上传后保留草稿并告知用户，重新发布须单独确认。',
  '补传或替换海报前须查询槽位，向用户说明是补传还是替换，并单独确认目标、版本和文件。非草稿先显式调用 transition_content_lifecycle 转草稿，再按新版本确认并调用 set_content_poster；该工具不允许删除海报。',
].join('\n');

// 创建服务器时注册各组工具与操作说明。
function compileTools(services: Services) {
  const registry = new ToolRegistry();
  registerLocalMediaTools(registry,services);
  registerCatalogTools(registry,services.client);
  // 缺视频查询和系统概览各使用一个管理端只读接口，直接返回后端结果。
  registerAdminQueryTools(registry, services.client);
  registerGenreTools(registry,services.client);
  registerMovieTools(registry,{client:services.client,allowedRoots:services.config.allowedRoots});
  registerSeriesTools(registry,services.client);
  // 电影和剧集共用一个简介修改工具，必要时自动转换生命周期并保留草稿。
  registerSynopsisTools(registry,services.client);
  registerUploadTools(registry,services);
  // 入库完成后只提示下一步，实际发布或修改范围由用户独立确认后执行。
  registerContentMaintenanceTools(registry,services.client);
  // 已有内容的海报走直接上传入口，按版本保护草稿槽位；创建内容继续使用暂存令牌。
  registerPosterTools(registry, { client: services.client, allowedRoots: services.config.allowedRoots });
  return registry.compile();
}

const workflows = new WeakMap<Services, ReturnType<typeof compileTools>>();

export function buildServer(services: Services): McpServer {
  const server = new McpServer({name:'movie-harbor',version:'0.1.0'},{instructions});
  let attach = workflows.get(services);
  if (!attach) {
    attach = compileTools(services);
    workflows.set(services, attach);
  }
  attach(server);
  return server;
}

// 作为入口启动时加载配置并建立标准输入输出连接。
export async function startStdio(env:NodeJS.ProcessEnv=process.env){
  const config=await loadConfig(env);
  const configPath=env.MOVIE_HARBOR_MCP_CONFIG;
  if(!configPath) throw new Error('缺少 MCP 配置');
  // 仅在配置与凭据验证成功后连接协议通道；连接错误只写 stderr，避免污染标准输出。
  return serveStdio(()=>buildServer(createServices(config)),{
    // 协议层报告错误时仅记录固定提示，不向日志转发配置或敏感诊断。
    onerror:()=>console.error('Movie Harbor MCP 协议连接失败'),
  });
}

const executed=process.argv[1]!==undefined&&import.meta.url===pathToFileURL(process.argv[1]).href;
if(executed){
  // 直接执行入口时把启动失败转为非零退出码，标准输出仍留给 MCP 协议。
  void startStdio().catch(()=>{ console.error('Movie Harbor MCP 启动失败：请检查本机配置和文件权限'); process.exitCode=1; });
}
