import assert from 'node:assert/strict';
import { test } from 'node:test';
import { Client, InMemoryTransport } from '@modelcontextprotocol/client';
import { McpServer } from '@modelcontextprotocol/server';
import { z } from 'zod';
import { ToolRegistry } from '../src/tool-workflow.js';

test('concurrent graph runs route to one named tool each, including a failed write', async () => {
  const registry = new ToolRegistry();
  const spec = {
    description: 'routing test', inputSchema: z.object({ id: z.number() }).strict(),
    outputSchema: z.object({ id: z.number() }), annotations: {},
  };
  const calls: string[] = [];
  for (const name of ['read', 'write']) {
    registry.registerTool(name, spec, async ({id}) => {
      calls.push(name + id);
      if (name === 'write') throw new Error('failed');
      return { content: [], structuredContent: {id} };
    });
  }
  const server = new McpServer({ name: 'test', version: '1' });
  registry.compile()(server);
  const client = new Client({ name: 'test', version: '1' });
  const [a,b] = InMemoryTransport.createLinkedPair();
  await server.connect(b);
  await client.connect(a);
  try {
    const [read,write] = await Promise.all([
      client.callTool({name:'read',arguments:{id:1}}),
      client.callTool({name:'write',arguments:{id:2}}),
    ]);
    assert.deepEqual(read.structuredContent,{id:1});
    assert.equal(write.isError,true);
    assert.deepEqual(calls.sort(),['read1','write2']);
  } finally {
    await client.close();
    await server.close();
  }
});
