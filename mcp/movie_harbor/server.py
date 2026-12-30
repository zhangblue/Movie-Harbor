"""服务入口：加载配置、注册工具，并启动 Streamable HTTP 或测试用的标准输入输出连接。"""

import argparse
import asyncio
from dataclasses import dataclass

import uvicorn
from starlette.datastructures import Headers
from mcp import types
from mcp.server.lowlevel import Server
from mcp.server.stdio import stdio_server
from starlette.responses import Response

from .client import WebsiteClient
from .common import ToolError, tool_progress
from .config import Config, load_config
from .contracts import CATALOG, INSTRUCTIONS
from .workflow import compile_workflow

# 默认地址沿用已部署服务；本地测试可以在独立端口运行同一入口。
HOST = "192.168.250.106"
PORT = 8082


@dataclass(frozen=True)
class Context:
    """把配置和后端连接显式传给各工具，测试时可换成模拟的网站。"""

    config: Config
    client: WebsiteClient


def build_server(context):
    """把协议层的 list 和 call 两种请求接到同一份工具目录与执行图。"""
    from .content import HANDLERS as content
    from .deletion import delete_content
    from .lifecycle import HANDLERS as lifecycle
    from .media import HANDLERS as media

    # 注册全部处理函数，启动时与公开工具目录逐一核对。
    graph = compile_workflow({**content, **lifecycle, **media, "delete_content": delete_content}, context)
    # 把 JSON 字段转成 SDK 的 Tool 对象，SDK 会为 tools/list 编码响应。
    tools = [types.Tool.model_validate(spec) for spec in CATALOG]
    names = {item.name for item in tools}

    async def list_tools(request_context, params):
        """列出函数时只读取目录，不访问视频网站。"""
        return types.ListToolsResult(tools=tools)

    async def call_tool(request_context, params):
        """执行指定名称的函数；错误响应只包含可公开的诊断。"""
        try:
            # 先查目录；拼错的名称不会触发任何网站请求。
            if params.name not in names:
                raise ToolError("validation_error", "未注册的工具名称")
            # await 等待异步 I/O，等待期间服务器仍可处理另一个客户端的请求。
            progress = tool_progress.set(request_context.session.report_progress)
            try:
                state = await graph.ainvoke({"name": params.name, "args": params.arguments or {}})
            finally:
                tool_progress.reset(progress)
            # state 是本次执行的状态字典，结果存放在约定的 result 键中。
            return types.CallToolResult.model_validate(state["result"])
        except ToolError as exc:
            # 业务拒绝和连接中断是两件事：前者以 isError 返回，调用者仍可继续查询。
            return types.CallToolResult.model_validate(exc.as_result())
        except Exception:
            # 底层文件和网络异常有时含服务器路径，不能原样发送给客户端。
            return types.CallToolResult.model_validate(ToolError("server_error").as_result())

    # SDK 接管 JSON-RPC 协议解析，业务代码只需要处理“列出”和“调用”。
    return Server("movie-harbor", version="0.1.0", instructions=INSTRUCTIONS,
                  on_list_tools=list_tools, on_call_tool=call_tool)


def http_app(server, host=HOST, port=PORT):
    """局域网客户端无需令牌；继续检查目标 Host、浏览器 Origin 和请求大小。"""
    authority = f"{host}:{port}"
    # stateless_http 表示每个请求都能独立执行。1 MiB 的上限只针对 MCP 消息；
    # 视频走服务端文件流，不会塞进这个请求体。
    app = server.streamable_http_app(stateless_http=True, host=host, max_request_body_size=1024 * 1024)

    # 这是 HTTP 请求的入口。scope 包含请求信息，receive 和 send 用来收发消息。
    async def guard(scope, receive, send):
        # lifespan 是启动、关闭等内部事件，只对真实 HTTP 请求检查以下字段。
        if scope["type"] == "http":
            # Host 是目标主机；Origin（浏览器才可能发送）描述页面来自哪里。
            # 这里不判断客户端的 IP，也没有客户端令牌。
            headers = Headers(scope=scope)
            if headers.getlist("host") != [authority] or headers.getlist("origin") not in ([], [f"http://{authority}"]):
                return await Response(status_code=403)(scope, receive, send)
            if scope["path"] != "/mcp" or scope["query_string"]:
                return await Response(status_code=404)(scope, receive, send)
        # 交还给 SDK 去读取请求、执行工具并写回 HTTP 响应。
        await app(scope, receive, send)

    return guard


async def main():
    """生产容器默认提供 HTTP；--stdio 让现有集成测试使用同一套工具。"""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stdio", action="store_true")
    options = parser.parse_args()
    # 先加载并验证网站密钥和目录，配置错误时不启动监听。
    config = load_config()
    client = WebsiteClient(config)
    try:
        server = build_server(Context(config, client))
        if options.stdio:
            # 进入上下文时打开输入输出流，退出时 SDK 自动关闭它们。
            async with stdio_server() as (reader, writer):
                await server.run(reader, writer, server.create_initialization_options())
        else:
            # 限定监听本机局域网地址，忽略代理转发头，与现有直连部署一致。
            settings = uvicorn.Config(http_app(server), host=HOST, port=PORT, proxy_headers=False)
            await uvicorn.Server(settings).serve()
    finally:
        # 即使启动失败或服务被停止，finally 也会关闭用于访问网站的连接池。
        await client.close()


if __name__ == "__main__":
    asyncio.run(main())
