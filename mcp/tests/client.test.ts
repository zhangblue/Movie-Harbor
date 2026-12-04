import assert from 'node:assert/strict';
import { createReadStream, writeFileSync } from 'node:fs';
import { mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import type { McpConfig } from '../src/config.js';
import { inspectAllowedFile } from '../src/services/path-policy.js';

const key = 'mhmcp_client-secret';
// 为当前测试准备隔离的文件、配置或服务并安排清理。
async function fixture(t: TestContext, handler: (req: IncomingMessage, res: ServerResponse) => void) {
  const directory = await realpath(await mkdtemp(join(tmpdir(), 'mh-mcp-client-')));
  const server = createServer(handler);
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(async () => {
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
    await rm(directory, { recursive: true, force: true });
  });
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('listen failed');
  const config: McpConfig = { baseUrl: new URL(`http://127.0.0.1:${address.port}`), apiKey: key, credentialDirectory: directory,
    allowedRoots: [directory], generatedRoot: directory, requestTimeoutMs: 300 };
  return { directory, config, server };
}

// Catches falling back to browser authentication or sending JSON with the wrong byte length.
// 验证客户端仅向配置的 API 发送 Bearer 凭据和准确 JSON 字节。
test('client sends Bearer only and exact JSON bytes to the configured API', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  const requests: Array<{ url: string | undefined; method: string | undefined; headers: IncomingMessage['headers']; body: Buffer }> = [];
  const { config } = await fixture(t, async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    requests.push({ url: req.url, method: req.method, headers: req.headers, body: Buffer.concat(chunks) });
    res.setHeader('content-type', 'application/json');
    res.end('{"ok":true}');
  });
  const client = createMovieHarborClient(config);
  assert.deepEqual(await client.json('GET', '/api/admin/genres'), { ok: true });
  assert.deepEqual(await client.json('PATCH', '/api/admin/movies/id?version=3', { name: '影片' }), { ok: true });
  for (const request of requests) {
    assert.equal(request.headers.authorization, `Bearer ${key}`);
    for (const header of ['cookie', 'origin', 'x-csrf-token']) assert.equal(request.headers[header], undefined);
  }
  assert.equal(requests[1]!.url, '/api/admin/movies/id?version=3');
  assert.equal(requests[1]!.headers['content-length'], String(Buffer.byteLength('{"name":"影片"}')));
  assert.equal(requests[1]!.body.toString(), '{"name":"影片"}');
});

// 验证 PUT 只向受控同源管理路径发送带 Bearer 的完整 JSON，其他方法和越界地址均在请求前拒绝。
test('client sends PUT JSON only to the configured administrative API', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  const requests: unknown[] = [];
  const { config } = await fixture(t, async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    requests.push({
      method: req.method, url: req.url, body: Buffer.concat(chunks).toString(),
      authorization: req.headers.authorization, contentType: req.headers['content-type'],
    });
    res.end('{"ok":true}');
  });
  const client = createMovieHarborClient(config);
  const path = '/api/admin/movies/00000000-0000-4000-8000-000000000001/privacy';
  for (const invalidPath of [`${config.baseUrl.origin}${path}`, '//example.com/api/admin/movies', '/api/admin/../public/movies']) {
    await assert.rejects(client.json('PUT', invalidPath, {}), { code: 'invalid_path' });
  }
  // 模拟 JavaScript 调用方绕过静态类型，确认运行时仍拒绝未授权的方法。
  await assert.rejects(Reflect.apply(client.json, client, ['DELETE', path]), { code: 'invalid_path' });
  assert.deepEqual(await client.json('PUT', path, { version: 3, is_private: true }), { ok: true });
  assert.deepEqual(requests, [{
    method: 'PUT', url: path, body: '{"version":3,"is_private":true}',
    authorization: `Bearer ${key}`, contentType: 'application/json',
  }]);
});

// Catches absolute/cross-origin paths and URL normalization escaping the administrative API.
// 验证客户端在发送网络请求前拒绝非受控路径。
test('client rejects uncontrolled paths before any network request', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  let requests = 0;
  const { config } = await fixture(t, (_req, res) => { requests++; res.end('{}'); });
  const client = createMovieHarborClient(config);
  for (const path of ['https://example.com/api/admin/genres', '//example.com/api/admin/genres', '/api/public/genres',
    '/api/admin/../../public', '/api/admin/%2e%2e/genres', '/api/admin/a#secret', '/api/admin/a\\b', '/api/admin/a\0b', '/api/admin/%00']) {
    await assert.rejects(client.json('GET', path), { code: 'invalid_path' });
  }
  assert.equal(requests, 0);
});

// Catches reflecting arbitrary backend text or credentials, and losing stable status classifications.
// 验证 HTTP 错误映射为安全中文消息并限制返回字段。
test('client maps HTTP errors to safe Chinese messages and bounded string fields', async t => {
  const { createMovieHarborClient, MovieHarborClientError } = await import('../src/services/movie-harbor-client.js');
  let status = 401;
  let fields: unknown = ['name'];
  const { config } = await fixture(t, (req, res) => {
    req.resume(); res.writeHead(status, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ error: `Authorization: Bearer ${key}`, fields }));
  });
  const client = createMovieHarborClient(config);
  for (const [http, code] of [[401, 'auth_required'], [403, 'forbidden'], [404, 'not_found'], [409, 'version_conflict'],
    [413, 'payload_too_large'], [415, 'unsupported_media'], [422, 'validation_error'], [429, 'rate_limited'], [500, 'server_error'], [302, 'http_error']] as const) {
    status = http;
    await assert.rejects(client.json('GET', '/api/admin/movies'), error => {
      assert.ok(error instanceof MovieHarborClientError);
      assert.equal(error.status, http); assert.equal(error.code, code);
      assert.deepEqual(error.fields, ['name']);
      assert.match(error.message, /[\u4e00-\u9fff]/);
      assert.doesNotMatch(JSON.stringify(error) + error.stack, /mhmcp_client-secret|Authorization|Bearer/);
      return true;
    });
  }
  for (fields of [null, ['name', 1], Array(33).fill('x'), ['x'.repeat(65)], [key]]) {
    await assert.rejects(client.json('GET', '/api/admin/movies'), error => {
      assert.deepEqual((error as {fields: string[]}).fields, []); return true;
    });
  }
});

// 验证上传收尾错误保留可信机器码，且不转发后端错误正文或路径。
test('client preserves the media upload finalization error code', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  let status = 500;
  const { config, directory } = await fixture(t, async (req, res) => {
    for await (const _ of req) {}
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(JSON.stringify({
      code: 'media_replace_finalization_failed', error: 'Bearer ' + key + ' /private/media/hidden',
    }));
  });
  const path = join(directory, 'poster.png');
  await writeFile(path, 'fixture image bytes');
  const file = await inspectAllowedFile(path, config.allowedRoots);
  const client = createMovieHarborClient(config);
  const endpoint = '/api/admin/media/movies/id/poster?version=3';
  await assert.rejects(client.upload(endpoint, file, 'image/png'), error => {
    assert.equal((error as { code: string }).code, 'media_replace_finalization_failed');
    assert.doesNotMatch(JSON.stringify(error) + String(error), /重试|mhmcp_|Bearer|\/private\/media/);
    return true;
  });
  status = 409;
  await assert.rejects(client.upload(endpoint, file, 'image/png'), { code: 'version_conflict' });
});

// Catches reflecting local paths or terminal control sequences through backend field names.
// 验证只接受安全的远端字段名，数组中有无效值时丢弃整个数组。
test('client accepts only safe remote field names and drops the entire invalid array', async t => {
  const { createMovieHarborClient, MovieHarborClientError } = await import('../src/services/movie-harbor-client.js');
  let fields: unknown;
  const { config } = await fixture(t, (req, res) => {
    req.resume(); res.writeHead(422, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ error: 'invalid input', fields }));
  });
  const client = createMovieHarborClient(config);
  const valid = ['duration_seconds', 'genre_ids', 'metadata.name', 'content-name', 'A' + 'x'.repeat(63)];
  const cases: Array<{ label: string; input: unknown; expected: string[] }> = [
    { label: 'snake dotted hyphen and 64-character names', input: valid, expected: valid },
    { label: 'Unix absolute path', input: ['name', '/Users/private/movie.mp4'], expected: [] },
    { label: 'Windows absolute path', input: ['name', 'C:\\private\\movie.mp4'], expected: [] },
    { label: 'TAB control', input: ['name', 'duration\tseconds'], expected: [] },
    { label: 'ESC control', input: ['name', '\u001b[31m'], expected: [] },
    { label: 'final newline', input: ['name', 'duration_seconds\n'], expected: [] },
    { label: 'relative slash path', input: ['name', 'media/video'], expected: [] },
    { label: 'colon', input: ['name', 'field:value'], expected: [] },
    { label: 'space', input: ['name', 'genre ids'], expected: [] },
    { label: 'nonletter start', input: ['name', '_private'], expected: [] },
    { label: 'empty field', input: ['name', ''], expected: [] },
    { label: 'nonstring field', input: ['name', 1], expected: [] },
  ];
  for (const { label, input, expected } of cases) {
    await /* 验证各种有效和无效字段名的子场景分别执行并核对过滤结果。 */ t.test(label, async () => {
      fields = input;
      await assert.rejects(client.json('GET', '/api/admin/movies'), error => {
        assert.ok(error instanceof MovieHarborClientError);
        assert.equal(error.code, 'validation_error');
        assert.deepEqual(error.fields, expected);
        return true;
      });
    });
  }
});

// Catches unbounded buffering, accepting non-JSON responses, or following redirects.
// 验证成功及错误响应体大小受限，且成功响应须为有效 JSON。
test('client bounds success and error response bodies and validates JSON', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  let status = 200; let payload = 'not json';
  const { config } = await fixture(t, (req, res) => { req.resume(); res.writeHead(status); res.end(payload); });
  const client = createMovieHarborClient(config);
  await assert.rejects(client.json('GET', '/api/admin/genres'), { code: 'invalid_response' });
  for (const [http, bytes] of [[200, 16 * 1024 * 1024 + 1], [422, 64 * 1024 + 1]]) {
    status = http!; payload = 'x'.repeat(bytes!);
    await assert.rejects(client.json('GET', '/api/admin/genres'), { code: 'response_too_large' });
  }
  status = 200; payload = JSON.stringify({ value: 'x'.repeat(70 * 1024) });
  assert.equal((await client.json<{value: string}>('GET', '/api/admin/series/id')).value.length, 70 * 1024);
});

// Catches a missing deadline, resolving truncated responses, and ignoring caller cancellation.
// 验证超时、远端中断和取消被安全处理，不暴露底层传输错误。
test('client handles timeout, remote interruption, and abort without exposing transport errors', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  let mode = 'hang';
  const { config } = await fixture(t, (req, res) => {
    req.resume();
    if (mode === 'cut') { res.writeHead(200, { 'content-length': '100' }); res.write('{'); res.destroy(); }
  });
  config.requestTimeoutMs = 40;
  await assert.rejects(createMovieHarborClient(config).json('GET', '/api/admin/genres'), { code: 'timeout' });
  mode = 'cut';
  await assert.rejects(createMovieHarborClient(config).json('GET', '/api/admin/genres'), { code: 'network_error' });
  mode = 'hang';
  const controller = new AbortController();
  const request = createMovieHarborClient(config, { signal: controller.signal }).json('GET', '/api/admin/genres');
  controller.abort(new Error(key));
  await assert.rejects(request, error => {
    assert.equal((error as {code: string}).code, 'network_error'); assert.doesNotMatch(String(error), /mhmcp_/); return true;
  });
});

// Catches using the requested path without revalidation or reporting bytes before write callbacks.
// 验证分段上传已检查文件时长度准确，进度只计文件字节。
test('client multipart declares checked media byte size separately from body length and file-only progress', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  let body: Buffer | undefined; let headers: IncomingMessage['headers'] | undefined;
  const { config, directory } = await fixture(t, async (req, res) => {
    const chunks = []; for await (const chunk of req) chunks.push(chunk);
    body = Buffer.concat(chunks); headers = req.headers; res.end('{"id":"video-1"}');
  });
  const path = join(directory, '影片.mp4');
  const payload = Buffer.alloc(1024 * 1024, 0x62); await writeFile(path, payload);
  const file = await inspectAllowedFile(path, config.allowedRoots);
  const progress: number[] = [];
  assert.deepEqual(await createMovieHarborClient(config).upload('/api/admin/media/movies/id/video?version=2', file, 'video/mp4', (sent, total) => {
    assert.equal(total, payload.length); progress.push(sent);
  }), { id: 'video-1' });
  assert.equal(headers!['x-media-byte-size'], String(payload.length));
  assert.equal(headers!['content-length'], String(body!.length));
  assert.ok(body!.length > payload.length);
  assert.equal(headers!.authorization, `Bearer ${key}`);
  assert.ok(body!.includes(payload));
  assert.match(body!.toString('utf8', 0, 200), /name="file"; filename="影片.mp4"/);
  assert.ok(progress.length > 1); assert.equal(progress.at(-1), payload.length);
  assert.ok(progress.every((sent, i) => sent > (progress[i - 1] ?? 0)));
});

// Catches missing pre/post identity checks, including same-size mutation during delivery.
// 验证分段上传拒绝上传前或上传期间发生变化的文件。
test('client multipart rejects files changed before or during upload', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  const { config, directory, server } = await fixture(t, async (req, res) => { for await (const _ of req) {} res.end('{}'); });
  let connections = 0;
  server.on('connection', () => { connections++; });
  const path = join(directory, 'video.mp4'); await writeFile(path, Buffer.alloc(256 * 1024, 0x61));
  const stale = await inspectAllowedFile(path, config.allowedRoots);
  await writeFile(path, 'changed');
  const client = createMovieHarborClient(config);
  await assert.rejects(client.upload('/api/admin/media/movies/id/video', stale, 'video/mp4'),
    { code: 'file_changed', name: 'MovieHarborClientError' });
  assert.equal(connections, 0, '上传前文件身份变化时不能先向服务端建立连接');
  await writeFile(path, Buffer.alloc(256 * 1024, 0x61));
  const current = await inspectAllowedFile(path, config.allowedRoots);
  let changed = false;
  await assert.rejects(client.upload('/api/admin/media/movies/id/video', current, 'video/mp4', () => {
    // 首次收到上传进度时用等长内容改写源文件，注入传输期间变化，使上传后身份复检必须拒绝。
    if (!changed) { changed = true; writeFileSync(path, Buffer.alloc(256 * 1024, 0x62)); }
  }), { code: 'file_changed', name: 'UploadFileChangedAfterSendError' });
});

// Catches treating uploads as a total deadline instead of measuring inactivity.
// 验证分段上传收到响应进展时刷新空闲超时，而 JSON 请求使用总时限。
test('client multipart refreshes inactivity on response progress while JSON keeps total deadline', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  // 收完请求后分段发送响应，让上传依靠持续进展刷新空闲时限，同时验证 JSON 请求仍受总时限约束。
  const { config, directory } = await fixture(t, async (req, res) => {
    for await (const _ of req) {}
    res.write('{');
    let ticks = 0;
    // 每 15 毫秒推进一次响应；客户端超时断开或第十次写完 JSON 时停止定时器，避免测试遗留任务。
    const timer = setInterval(() => {
      if (res.destroyed) { clearInterval(timer); return; }
      if (++ticks === 10) { clearInterval(timer); res.end('}'); } else res.write(' ');
    }, 15);
  });
  config.requestTimeoutMs = 70;
  const path = join(directory, 'video.mp4'); await writeFile(path, 'video');
  const file = await inspectAllowedFile(path, config.allowedRoots);
  const client = createMovieHarborClient(config);
  assert.deepEqual(await client.upload('/api/admin/media/movies/id/video', file, 'video/mp4'), {});
  await assert.rejects(client.json('GET', '/api/admin/genres'), { code: 'timeout' });
});

// Catches a request or file source surviving a remote close or timeout during upload.
// 验证远端关闭连接或超时时分段上传失败。
test('client multipart fails on remote close and timeout', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  let cut = true;
  const { config, directory } = await fixture(t, (req, res) => { if (cut) req.socket.destroy(); else req.resume(); });
  config.requestTimeoutMs = 70;
  const path = join(directory, 'video.mp4'); await writeFile(path, Buffer.alloc(1024 * 1024));
  const file = await inspectAllowedFile(path, config.allowedRoots);
  const client = createMovieHarborClient(config);
  await assert.rejects(client.upload('/api/admin/media/movies/id/video', file, 'video/mp4'), { code: 'network_error' });
  cut = false;
  await assert.rejects(client.upload('/api/admin/media/movies/id/video', file, 'video/mp4'), { code: 'timeout' });
});

// Catches reopening a replaced pathname after preflight, rather than using the validated descriptor.
// 验证读取前路径被替换时，分段上传仍使用原打开文件并识别变化。
test('multipart keeps the opened file identity when the path is replaced before reading', async t => {
  const { createUploadStream } = await import('../src/services/upload-stream.js');
  const { renameSync } = await import('node:fs');
  const { Writable } = await import('node:stream');
  const { directory, config } = await fixture(t, (_req, res) => res.end('{}'));
  const path = join(directory, 'video.mp4');
  await writeFile(path, 'original-file');
  const file = await inspectAllowedFile(path, config.allowedRoots);
  const chunks: Buffer[] = [];
  const sink = new Writable({ /* 测试上传时收集写入的数据块并完成写入回调。 */ write(chunk, _encoding, callback) { chunks.push(chunk); callback(); } });
  let stream: ReturnType<typeof createReadStream> | undefined;
  await assert.rejects(createUploadStream(file, config.allowedRoots, 'video/mp4').writeTo(sink, {
    // 测试读取开始后替换路径，验证上传仍使用原句柄并检测变化。
    onStream(source) {
      stream = source as ReturnType<typeof createReadStream>;
      renameSync(path, join(directory, 'original.mp4'));
      writeFileSync(path, 'replaced-file');
    },
  }), { code: 'file_changed' });
  const body = Buffer.concat(chunks).toString();
  assert.match(body, /original-file/); assert.doesNotMatch(body, /replaced-file/);
  assert.equal(stream!.destroyed, true);
});

// Catches rejecting authorized converted output or accidentally trusting its parent/sibling directory.
// 验证上传接受独立生成目录，但拒绝其父目录和兄弟目录。
test('client multipart accepts an independent generated root but refuses its parent and siblings', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  const { mkdir } = await import('node:fs/promises');
  const { directory, config } = await fixture(t, async (req, res) => { for await (const _ of req) {} res.end('{"ok":true}'); });
  const input = join(directory, 'input'); const output = join(directory, 'generated'); const sibling = join(directory, 'generated-extra');
  await Promise.all([mkdir(input), mkdir(output), mkdir(sibling)]);
  config.allowedRoots = [input]; config.generatedRoot = output;
  const generated = join(output, '00000000-0000-4000-8000-000000000001.mp4');
  await writeFile(generated, 'converted');
  const client = createMovieHarborClient(config);
  assert.deepEqual(await client.upload('/api/admin/media/movies/id/video', await inspectAllowedFile(generated, [output]), 'video/mp4'), { ok: true });
  for (const path of [join(directory, 'parent.mp4'), join(sibling, 'sibling.mp4')]) {
    await writeFile(path, 'outside');
    const checked = await inspectAllowedFile(path, [directory]);
    await assert.rejects(client.upload('/api/admin/media/movies/id/video', checked, 'video/mp4'), { code: 'file_changed' });
  }
});

// 按媒体槽位发送声明头，海报和暂存入口即使收到标记为视频的文件也沿用原协议。
test('media byte size follows the video slot and is omitted for posters and subtitles', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  const declared: unknown[] = [];
  const { config, directory } = await fixture(t, async (req, res) => {
    for await (const _ of req) {}
    declared.push(req.headers['x-media-byte-size']);
    res.end('{}');
  });
  const path = join(directory, 'picked.png');
  await writeFile(path, 'image');
  const file = await inspectAllowedFile(path, config.allowedRoots);
  const client = createMovieHarborClient(config);
  await client.upload('/api/admin/media/episodes/id/video?version=1', file, 'image/png');
  await client.upload('/api/admin/media/movies/id/poster?version=1', file, 'video/mp4');
  await client.upload('/api/admin/media/posters/stage', file, 'image/png');
  await client.upload('/api/admin/media/episodes/id/subtitle?version=1&series_version=2', file, 'text/vtt');
  assert.deepEqual(declared, ['5', undefined, undefined, undefined]);
});

// 字幕走普通输入目录，不借用生成视频的目录授权，请求携带原始字节和正确 MIME。
test('subtitle multipart preserves both formats and refuses the separate generated directory', async t => {
  const { createMovieHarborClient } = await import('../src/services/movie-harbor-client.js');
  const { mkdir } = await import('node:fs/promises');
  const requests: Array<{ url: string | undefined; body: Buffer }> = [];
  const { config, directory } = await fixture(t, async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    requests.push({ url: req.url, body: Buffer.concat(chunks) });
    res.end('{}');
  });
  const input = join(directory, 'input');
  const generated = join(directory, 'generated');
  await Promise.all([mkdir(input), mkdir(generated)]);
  config.allowedRoots = [input];
  config.generatedRoot = generated;
  const path = '/api/admin/media/movies/id/subtitle?version=2';
  const client = createMovieHarborClient(config);
  for (const [extension, mimeType, contents] of [
    ['vtt', 'text/vtt', '\ufeffWEBVTT\r\n\r\n00:00.000 --> 00:01.000\r\n字幕\r\n'],
    ['ssa', 'text/x-ssa', '[Script Info]\r\nTitle: 字幕\r\nScriptType: v4.00\r\n'],
  ] as const) {
    const name = `source.${extension}`;
    const bytes = Buffer.from(contents);
    const source = join(input, name);
    const output = join(generated, name);
    await Promise.all([writeFile(source, bytes), writeFile(output, bytes)]);
    await client.upload(path, await inspectAllowedFile(source, [input]), mimeType);
    await assert.rejects(client.upload(path, await inspectAllowedFile(output, [generated]), mimeType), { code: 'file_changed' });
    assert.equal(requests.length, 1);
    const request = requests.pop();
    assert.equal(request?.url, path);
    assert.ok(request?.body.includes(Buffer.from(`name="file"; filename="${name}"\r\nContent-Type: ${mimeType}\r\n\r\n`)));
    assert.ok(request.body.includes(bytes));
  }
});

// 服务端仅在约定 HTTP 状态下提供可信容量、声明或提交不明错误码，其余正文均不应转发。
test('client preserves bounded video capacity and declaration errors only for their matching status', async () => {
  const { mapHttpError } = await import('../src/services/error-mapper.js');
  for (const [status, code] of [[503, 'storage_capacity_unavailable'], [507, 'storage_space_low'],
    [400, 'declared_size_invalid'], [400, 'declared_size_mismatch'], [500, 'media_replace_outcome_unknown']] as const) {
    const payload = { code, error: 'Bearer ' + key + ' /srv/media/private', fields: ['metadata'] };
    const mapped = mapHttpError(status, payload, key);
    assert.equal(mapped.code, code);
    assert.deepEqual(mapped.fields, []);
    assert.doesNotMatch(mapped.message + JSON.stringify(mapped), /Bearer|mhmcp_|private/);
    assert.notEqual(mapHttpError(409, payload, key).code, code);
  }
});
