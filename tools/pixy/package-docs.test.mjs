import assert from 'node:assert/strict';
import test from 'node:test';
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
