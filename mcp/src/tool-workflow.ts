import { tool } from 'langchain';
import { Annotation, END, START, StateGraph } from '@langchain/langgraph';
import type { CallToolResult, McpServer, ToolAnnotations } from '@modelcontextprotocol/server';
import { z } from 'zod';

type InputSchema = z.ZodType<Record<string, unknown>, Record<string, unknown>>;

interface ToolSpec<S extends InputSchema = InputSchema> {
  description: string;
  inputSchema: S;
  outputSchema: z.ZodType;
  annotations: ToolAnnotations;
}

const invocation = Annotation.Root({
  name: Annotation<string>(),
  args: Annotation<Record<string, unknown>>(),
  result: Annotation<CallToolResult>(),
});

type Invocation = typeof invocation.State;

// 工具名由 MCP 客户端指定。每次运行仅进入对应节点，写操作没有重试边。
export class ToolRegistry {
  private readonly definitions = new Map<string, {
    spec: ToolSpec;
    run: (state: Invocation) => Promise<{ result: CallToolResult }>;
  }>();

  registerTool<S extends InputSchema>(name: string, spec: ToolSpec<S>, execute: (input: z.output<S>, signal?: AbortSignal) => Promise<CallToolResult>) {
    if (this.definitions.has(name)) throw new Error('Duplicate tool: ' + name);
    const schema: InputSchema = spec.inputSchema;
    const action = tool((input, config) => execute(spec.inputSchema.parse(input), config.signal), { name, description: spec.description, schema });
    this.definitions.set(name, {
      spec,
      run: async ({args}) => ({ result: await action.invoke(args) }),
    });
  }

  compile() {
    const nodes = Object.fromEntries(Array.from(this.definitions, ([name, def]) => [name, def.run]));
    const graph = new StateGraph(invocation).addNode(nodes);
    const names = Object.keys(nodes);
    graph.addConditionalEdges(START, state => state.name, names);
    for (const name of names) graph.addEdge(name, END);
    const workflow = graph.compile();

    return (server: McpServer) => {
      for (const [name, {spec}] of this.definitions) {
        server.registerTool(name, spec, async (args, context) => {
          const state = await workflow.invoke({name, args}, {signal: context.mcpReq.signal});
          return state.result;
        });
      }
    };
  }
}
