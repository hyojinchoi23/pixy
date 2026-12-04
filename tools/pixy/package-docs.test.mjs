import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { productName } from './identity/names.mjs';
import { convertPackageDoc } from './package-docs.mjs';

test('renames the same names in prose and fenced examples at token boundaries', () => {
  const input = [
    'Pi runs with PI_OFFLINE and reads ~/.pi/agent or .pi.',
    'See [Pi-specific settings](settings.md#configure-pi).',
    'Keep api, pipe, pixy, spin, PiLike, copy_pi, api.pi.json, and XPI_OFFLINE.',
    '~~~sh',
    'PI_NEW_FEATURE=1 pi -e .pi/extensions/hello.ts',
    '~~~',
    '~~~json',
    '{"name": "demo", "pi": {"extensions": ["./hello.ts"]}, "piConfig": {}}',
    '~~~',
    '~~~ts',
    'import { Type } from "@mariozechner/pi-ai";',
    'import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";',
    'import { something } from "@earendil-works/pi-schema";',
    'export default function (pi: ExtensionAPI) { pi.registerTool(hello); }',
    '~~~',
  ].join('\n');
  const expected = [
    'Pixy runs with PIXY_OFFLINE and reads ~/.pixy/agent or .pixy.',
    'See [Pixy-specific settings](settings.md#configure-pixy).',
    'Keep api, pipe, pixy, spin, PiLike, copy_pi, api.pi.json, and XPI_OFFLINE.',
    '~~~sh',
    'PIXY_NEW_FEATURE=1 pixy -e .pixy/extensions/hello.ts',
    '~~~',
    '~~~json',
    '{"name": "demo", "pixy": {"extensions": ["./hello.ts"]}, "pixyConfig": {}}',
    '~~~',
    '~~~ts',
    'import { Type } from "pixy-ai";',
    'import type { ExtensionAPI } from "pixy-coding-agent";',
    'import { something } from "pixy-schema";',
    'export default function (pixy: ExtensionAPI) { pixy.registerTool(hello); }',
    '~~~',
  ].join('\n');
  const converted = convertPackageDoc('docs/extensions.md', input);
  assert.equal(converted, expected);
  assert.equal(convertPackageDoc('docs/extensions.md', converted), expected);
});

test('preserves catalog values and original descriptions of removed services', () => {
  const catalog = 'Pi fetches the model catalog from https://pi.dev or https://pi.dev/models?pi-version=1.7.1.';
  const removed = [
    'Use /share in Pi to upload the session.',
    'Set PI_SKIP_VERSION_CHECK to disable Pi version checks.',
    'Set PI_SELF_UPDATE_COMMAND to update Pi with a wrapper.',
    'Log in to Radius in Pi.',
  ].join('\n');
  assert.equal(
    convertPackageDoc('docs/services.md', [catalog, removed, 'Run pi update --models.'].join('\n')),
    [catalog.replace(/^Pi/, 'Pixy'), removed, 'Run pixy update --models.'].join('\n'),
  );
  const radius = '### Radius\n\nRun /login radius in Pi.\n\n#### Authentication\n\nPi stores credentials.\n\n';
  assert.equal(
    convertPackageDoc('docs/providers.md', radius + '### OpenRouter\n\nUse Pi to select a model.'),
    radius + '### OpenRouter\n\nUse Pixy to select a model.',
  );
});

test('protects complete URLs and maps the explicit product site', () => {
  const links = [
    '[Pi kit documentation](https://github.com/docker/sbx-kits-contrib/tree/main/pi)',
    '<https://pi.dev/>',
    'http://example.invalid/pi?config=piConfig;name=pi',
    'https://example.invalid/pi(sdk)/pi#configure-pi',
  ];
  const input = [...links, '[Pi site](https://pi.dev)'].join('\n');
  const expected = [
    links[0].replace('Pi kit', 'Pixy kit'),
    ...links.slice(1),
    `[Pixy site](${productName('provider.attributionUrl')})`,
  ].join('\n');
  assert.equal(convertPackageDoc('docs/containerization.md', input), expected);
});

test('preserves the matching checkout directory on the line immediately after clone', () => {
  const input = [
    'git clone https://github.com/earendil-works/pi',
    'cd pi',
    'cd pi',
    'git clone https://example.invalid/another.git',
    'cd pi',
    'git clone https://github.com/earendil-works/pi.git',
    'cd pi',
    'git clone https://github.com/earendil-works/pi.git',
    '',
    'cd pi',
  ].join('\n');
  assert.equal(convertPackageDoc('README.md', input), input
    .replace('cd pi\ncd pi', 'cd pi\ncd pixy')
    .replace('another.git\ncd pi', 'another.git\ncd pixy')
    .replace('\n\ncd pi', '\n\ncd pixy'));
});

test('renames the credential command on a line with a removed Radius service', () => {
  const input = '`pi auth login <provider>` logs in to a provider in the terminal and exits, without starting a session. It signs in with an account and opens the browser, like `/login <provider>`. Providers without account sign-in ask for an API key. Logging in to Radius also adds the Radius MCP server to `~/.pi/agent/mcp.json` when no global server uses that login yet. It requires an interactive terminal.';
  assert.equal(convertPackageDoc('docs/cli.md', input), input.replace('`pi auth login', '`pixy auth login'));
});

test('rejects a symbolic link when writing packaged docs', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'pixy-package-docs-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const output = join(root, 'output');
  const link = join(root, 'docs', 'linked.md');
  mkdirSync(join(root, 'docs'));
  mkdirSync(join(root, 'examples'));
  for (const file of ['README.md', 'CHANGELOG.md', 'source.md']) writeFileSync(join(root, file), 'test fixture');
  symlinkSync(join(root, 'source.md'), link, 'file');
  const script = fileURLToPath(new URL('./package-docs.mjs', import.meta.url));
  const run = spawnSync(process.execPath, [script, root, output], { encoding: 'utf8' });
  assert.ifError(run.error);
  assert.equal(run.status, 1, run.stderr);
  assert.ok(run.stderr.includes(link), run.stderr);
  assert.equal(existsSync(join(output, 'docs', 'linked.md')), false);
});
