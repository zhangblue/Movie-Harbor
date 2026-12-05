import { serve } from '@hono/node-server';
import { createMcpHandler } from '@modelcontextprotocol/server';
import { pathToFileURL } from 'node:url';
import { loadConfig } from './config.js';
import { buildServer, createServices, type Services } from './server.js';

// 仅监听 Ubuntu 的局域网接口，同时使用该地址核验 Host 和 Origin。
const hostname = '192.168.250.106';
export const port = 8082;
const origin = `http://${hostname}:${port}`;

// 每次调用先核验 Host 和 Origin，再由 SDK 处理协议协商和 JSON/SSE 响应。
export function httpEndpoint(services: Services) {
  const handler = createMcpHandler(() => buildServer(services), { maxRequestBodySize: 1024 * 1024 });
  return {
    close: handler.close,
    async fetch(request: Request) {
      const url = new URL(request.url);
      if (url.origin !== origin || (request.headers.has('origin') && request.headers.get('origin') !== origin)) return new Response(null, {status:403});
      if (url.pathname !== '/mcp' || url.search) return new Response(null, {status:404});
      return handler.fetch(request);
    },
  };
}

// 文件路径策略与网站认证由服务器配置决定。
async function main() {
  const config = await loadConfig(process.env);
  const endpoint = httpEndpoint(createServices(config));
  const server = serve({ fetch: endpoint.fetch, hostname, port });
  process.once('SIGTERM', () => { server.close(); void endpoint.close(); });
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  void main().catch(() => { console.error('Movie Harbor HTTP MCP 启动失败，请检查配置及私有文件权限'); process.exitCode=1; });
}
