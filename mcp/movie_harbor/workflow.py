"""把一次工具调用映射到一个 LangGraph 节点，再调用对应 LangChain 工具。"""

from typing import TypedDict

from langchain.tools import tool
from langgraph.graph import END, START, StateGraph

from .contracts import CATALOG, validate_input, validate_output


class Invocation(TypedDict, total=False):
    """一次调用独享一份状态，防止同时执行的请求互相覆盖参数或结果。"""

    name: str
    args: dict
    result: dict


def make_node(spec, handler, context):
    """为一个工具准备参数检查、实际业务调用和结果检查。"""
    # @tool 将普通异步函数包装为 LangChain 工具；args_schema 描述可接受的字段。
    @tool(spec["name"], args_schema=spec["inputSchema"], description=spec["description"])
    async def action(**kwargs):
        """执行当前工具，并把网站客户端等公共依赖交给它。"""
        # **kwargs 把调用方按名字传入的参数收集为字典，context 由服务端注入。
        return await handler(kwargs, context)

    async def run(state):
        """图进入该节点时先检查输入，参数有误时绝不发起网站写入。"""
        args = validate_input(spec["name"], state["args"])
        # ainvoke 是 LangChain 的异步调用入口。一次请求只在这里执行一次业务函数。
        response = await action.ainvoke(args)
        # 工具报告部分失败时有独立的错误结构，不能按成功结果的字段来检查。
        if not response.get("isError"):
            validate_output(spec["name"], response.get("structuredContent"))
        return {"result": response}

    return run


def compile_workflow(handlers, context, catalog=CATALOG):
    """启动时编译一次执行图；每个请求只走所指定节点，再结束。"""
    names = [spec["name"] for spec in catalog]
    if len(set(names)) != len(names) or set(names) != handlers.keys():
        raise ValueError("工具目录与 Python 处理函数不匹配")
    # StateGraph 是一张尚未执行的流程图，Invocation 说明节点之间传递哪些字段。
    graph = StateGraph(Invocation)
    for spec in catalog:
        name = spec["name"]
        graph.add_node(name, make_node(spec, handlers[name], context))
        # 无自动重试或循环，避免非幂等的创建、上传等操作被重复执行。
        graph.add_edge(name, END)
    # 例如 list_genres 的路径为 START → list_genres → END。此处无需模型或 API key。
    graph.add_conditional_edges(START, lambda state: state["name"], names)
    return graph.compile()
