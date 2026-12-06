"""以真正的 JSON-RPC 消息验证 HTTP 客户端免令牌、网站端带凭据的完整路径。"""

import asyncio
import json
import unittest
from pathlib import Path

import httpx

from movie_harbor.client import WebsiteClient
from movie_harbor.common import ToolError
from movie_harbor.config import Config
from movie_harbor.contracts import CATALOG, validate_input
from movie_harbor.server import Context, build_server, http_app


class TransportTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        """用内存中的网站代替生产网站；协议和工具均运行真正的实现。"""
        self.requests = []
        config = Config("http://website.test", "mhmcp_private", Path("/tmp"), (), Path("/tmp/generated"), 1)
        def website(request):
            self.requests.append(request)
            return httpx.Response(200, json=[])
        self.backend = WebsiteClient(config, transport=httpx.MockTransport(website))
        self.addAsyncCleanup(self.backend.close)
        server = build_server(Context(config, self.backend))
        app = http_app(server)
        # ASGITransport 不会自动发送 lifespan，测试需手工启动会话管理器。
        ready, stop = asyncio.Event(), asyncio.Event()

        async def serve():
            # AnyIO 的会话必须在同一任务内启动和结束，与 Uvicorn 的行为一致。
            async with server.session_manager.run():
                ready.set()
                await stop.wait()

        task = asyncio.create_task(serve())
        await ready.wait()

        async def shutdown():
            stop.set()
            await task

        self.addAsyncCleanup(shutdown)
        self.client = await self.enterAsyncContext(httpx.AsyncClient(
            transport=httpx.ASGITransport(app=app), base_url="http://192.168.250.106:8082"
        ))

    async def rpc(self, method, params):
        """旧版协议可能通过 SSE 返回数据，解析 data 行后再比对 JSON。"""
        reply = await self.client.post("/mcp", json={"jsonrpc":"2.0", "id":1, "method":method, "params":params},
                                       headers={"Accept":"application/json, text/event-stream"})
        self.assertEqual(reply.status_code, 200, reply.text[:200])
        data = next((s[6:] for s in reply.text.splitlines() if s.startswith("data: ")), reply.text)
        return json.loads(data)["result"]

    async def test_contract_and_website_auth(self):
        """列出完整契约，实际调用只读工具，确认网站令牌只出现在下游。"""
        hello = await self.rpc("initialize", {"protocolVersion":"2025-11-25", "capabilities":{},
                                              "clientInfo":{"name":"test", "version":"1"}})
        self.assertEqual(hello["serverInfo"]["name"], "movie-harbor")
        self.assertEqual((await self.rpc("tools/list", {}))["tools"], CATALOG)
        result = await self.rpc("tools/call", {"name":"list_genres", "arguments":{}})
        self.assertFalse(result.get("isError"), result)
        self.assertEqual(result["structuredContent"], {"genres":[], "next_actions":[]})
        self.assertEqual(len(self.requests), 1)
        self.assertEqual(self.requests[0].url.path, "/api/admin/genres")
        self.assertEqual(self.requests[0].headers["authorization"], "Bearer mhmcp_private")
        self.assertNotIn("mhmcp_private", json.dumps(result))

    async def test_invalid_arguments_never_reach_website(self):
        """错误的查询和未确认的写入可并发返回，均不应访问后端。"""
        calls = [("list_genres", {"secret_field": 42}), ("create_movie", {"confirmed":False})]
        results = await asyncio.gather(*(self.rpc("tools/call", {"name":n,"arguments":a}) for n,a in calls))
        self.assertTrue(all(item["isError"] for item in results))
        self.assertNotIn("secret_field", json.dumps(results))
        self.assertEqual(self.requests, [])

    async def test_origin_and_request_limit(self):
        """其他来源、错误路径及超大请求在执行工具前被拒绝。"""
        for headers in [{"Host":"other.test"}, {"Origin":"http://other.test"}]:
            self.assertEqual((await self.client.post("/mcp", headers=headers)).status_code, 403)
        self.assertEqual((await self.client.post("/mcp?a=b")).status_code, 404)
        self.assertEqual((await self.client.post("/mcp", content=b"a" * (1024*1024+1))).status_code, 413)

    async def test_website_target_is_fixed(self):
        """客户端提供的任意网址不能成为网站令牌的发送目的地。"""
        for path in ["http://other.test/", "/api/admin/../users", "/api/admin/%2fother"]:
            with self.assertRaises(ToolError):
                await self.backend.json("GET", path)
        self.assertEqual(self.requests, [])


class ContractTests(unittest.TestCase):
    def test_page_accepts_json_integer_written_as_decimal(self):
        args = validate_input("list_missing_videos", {"content_type": "movie", "page": 1.0})
        self.assertIs(type(args["page"]), int)

    def test_uuid_must_end_at_last_digit(self):
        """数字后多一个换行也应拒绝；大小写均是合法 UUID。"""
        args = {"series_id": "ABCDEFAB-ABCD-0000-0000-000000000000"}
        validate_input("get_series_structure", args)
        args["series_id"] += "\n"
        with self.assertRaises(ToolError):
            validate_input("get_series_structure", args)
