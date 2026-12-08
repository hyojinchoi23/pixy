import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const [binary, ...extra] = process.argv.slice(2);
if (!binary || extra.length) {
  console.error('usage: node tools/pixy/app-replay/default-tools.mjs <pixy-binary>');
  process.exit(2);
}

const pixy = realpathSync(binary);
const withMock = fileURLToPath(new URL('../with-mock.sh', import.meta.url));
const work = mkdtempSync(join(tmpdir(), 'pixy-default-tools-'));
try {
  const agent = join(work, 'agent');
  const requests = join(work, 'requests');
  const serverLog = join(work, 'server.log');
  const port = process.env.MOCK_LLM_PORT ?? '47431';
  mkdirSync(agent);
  mkdirSync(requests);
  writeFileSync(join(agent, 'models.json'), JSON.stringify({ providers: { mock: {
    baseUrl: `http://127.0.0.1:${port}/s/hello`,
    api: 'openai-completions',
    apiKey: 'test-key',
    models: [{ id: 'mock-1', name: 'Mock 1', contextWindow: 128000, maxTokens: 4096 }],
  } } }));
  const result = spawnSync('bash', [
    withMock, pixy, '--agent-dir', agent, '--no-session', '--offline', '--no-approve',
    '--provider', 'mock', '--model', 'mock-1', '-p', 'Hello',
  ], {
    cwd: work,
    encoding: 'utf8',
    env: {
      PATH: process.env.PATH, HOME: work, NO_PROXY: '127.0.0.1',
      MOCK_LLM_MODE: 'original', MOCK_LLM_PORT: port, MOCK_LLM_LOG_DIR: requests,
      MOCK_LLM_SERVER_LOG: serverLog, MOCK_LLM_WAIT_SECONDS: '20',
    },
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(result.stderr + (existsSync(serverLog) ? readFileSync(serverLog, 'utf8') : ''));
  }
  assert.match(result.stdout, /Hello from mock/);
  const first = readdirSync(requests).filter((file) => /^hello-completions-0-.*\.json$/.test(file));
  assert.equal(first.length, 1);
  const request = JSON.parse(readFileSync(join(requests, first[0]), 'utf8'));
  const tools = request.tools.map((tool) => tool.function?.name ?? tool.custom?.name);
  assert.equal(tools.length, 1);
  assert.ok(tools[0] === 'bash' || (process.platform === 'win32' && tools[0] === 'powershell'), JSON.stringify(tools));
  console.log(`Pixy default first request declares only ${tools[0]}`);
} finally {
  rmSync(work, { recursive: true, force: true });
}
