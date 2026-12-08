import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createMockServer } from '../../mock-llm/server.mjs';
import { trackProcessTree, waitForClose } from '../e5/process-tree.mjs';

const [binary, ...extra] = process.argv.slice(2);
if (!binary || extra.length) {
  console.error('usage: node tools/pixy/app-replay/default-tools.mjs <pixy-binary>');
  process.exit(2);
}

const pixy = realpathSync(binary);
const scenarios = fileURLToPath(new URL('../../mock-llm/scenarios/', import.meta.url));
const work = mkdtempSync(join(tmpdir(), 'pixy-default-tools-'));
const controller = new AbortController();
const interrupt = () => controller.abort(new Error('Default tools check interrupted'));
process.on('SIGINT', interrupt);
process.on('SIGTERM', interrupt);
let server;
try {
  const agent = join(work, 'agent');
  const requests = join(work, 'requests');
  mkdirSync(agent);
  mkdirSync(requests);
  server = createMockServer('original', scenarios, { requestLog: requests });
  await once(server.listen(0, '127.0.0.1'), 'listening');
  const { port } = server.address();
  writeFileSync(join(agent, 'models.json'), JSON.stringify({ providers: { mock: {
    baseUrl: `http://127.0.0.1:${port}/s/hello`,
    api: 'openai-completions',
    apiKey: 'test-key',
    models: [{ id: 'mock-1', name: 'Mock 1', contextWindow: 128000, maxTokens: 4096 }],
  } } }));
  const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(180_000)]);
  signal.throwIfAborted();
  const child = spawn(pixy, [
    '--agent-dir', agent, '--no-session', '--offline', '--no-approve',
    '--provider', 'mock', '--model', 'mock-1', '-p', 'Hello',
  ], {
    cwd: work,
    detached: process.platform !== 'win32',
    stdio: ['ignore', 'pipe', 'pipe'],
    env: {
      PATH: process.env.PATH, HOME: work, NO_PROXY: '127.0.0.1',
    },
  });
  const terminate = process.platform === 'win32' ? () => child.kill('SIGKILL') : trackProcessTree(child);
  const closed = new Promise((resolve) => child.once('close', () => resolve(true)));
  let stdout = '';
  let stderr = '';
  child.stdout.setEncoding('utf8').on('data', (chunk) => { stdout += chunk; });
  child.stderr.setEncoding('utf8').on('data', (chunk) => { stderr += chunk; });
  try {
    const [status] = await once(child, 'exit', { signal });
    await terminate();
    if (!await waitForClose(closed)) throw new Error('Could not confirm Pixy output closed');
    if (status !== 0) throw new Error(stderr || `Pixy exited with ${child.signalCode ?? status}`);
  } finally {
    try {
      await terminate();
    } finally {
      child.stdout.destroy();
      child.stderr.destroy();
    }
  }
  assert.match(stdout, /Hello from mock/);
  const first = readdirSync(requests).filter((file) => /^hello-completions-0-.*\.json$/.test(file));
  assert.equal(first.length, 1);
  const request = JSON.parse(readFileSync(join(requests, first[0]), 'utf8'));
  const tools = request.tools.map((tool) => tool.function?.name ?? tool.custom?.name);
  assert.equal(tools.length, 1);
  assert.ok(tools[0] === 'bash' || (process.platform === 'win32' && tools[0] === 'powershell'), JSON.stringify(tools));
  console.log(`Pixy default first request declares only ${tools[0]}`);
} finally {
  if (server?.listening) {
    const closed = once(server, 'close');
    server.close();
    server.closeAllConnections();
    await closed;
  }
  process.off('SIGINT', interrupt);
  process.off('SIGTERM', interrupt);
  rmSync(work, { recursive: true, force: true });
}
