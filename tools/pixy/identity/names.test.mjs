import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import table from './names.json' with { type: 'json' };
import { renderRust, validateNames } from './generate.mjs';
import { nameKind, originalName, productName } from './names.mjs';

const executable = { id: 'app.executable', kind: 'cliName', product: 'pixy', original: 'pixy' };
const selfTarget = { id: 'cli.updateSelfTarget', kind: 'cliTarget', product: 'pixy', original: 'pi' };
const offline = {
  id: 'env.offline', kind: 'envKey', product: 'PIXY_OFFLINE', original: 'PI_OFFLINE',
  envRoles: ['input', 'cliOutput'],
};

test('looks up the two meanings of pixy independently', () => {
  assert.doesNotThrow(() => validateNames([executable, selfTarget]));
  for (const { id, product, original, kind } of [executable, selfTarget]) {
    assert.equal(productName(id), product);
    assert.equal(originalName(id), original);
    assert.equal(nameKind(id), kind);
  }
  assert.throws(() => productName('app.missing'), /unknown identity ID: app\.missing/);
});

test('validates the table and its environment and external contracts', () => {
  assert.doesNotThrow(() => validateNames(table));
  assert.deepEqual(table.find(({ id }) => id === offline.id), offline);
  assert.equal(productName('env.aiAgent'), 'AI_AGENT');
  assert.equal(productName('cli.aiAgentValue'), 'pixy');
  for (const id of ['env.codingAgentDir', 'env.codingAgentSessionDir']) {
    assert.match(productName(id), /^PIXY_CODING_AGENT_(SESSION_)?DIR$/);
    assert.equal(originalName(id), productName(id));
  }
  assert.equal(productName('external.catalogVersionQuery'), 'pi-version');
  assert.equal(nameKind('external.catalogVersionQuery'), 'external');
  assert.throws(() => validateNames([{ ...offline, envRoles: [] }]), /envRoles/);
});

test('rejects duplicate IDs and ambiguous keys in either direction within a consumer', () => {
  assert.throws(() => validateNames([executable, executable]), /duplicate identity ID/);
  const alias = { ...offline, id: 'env.alias', original: 'PI_ALIAS' };
  assert.throws(() => validateNames([offline, alias]), /duplicate product key.*environment/);
  const previous = { ...offline, id: 'env.previous', product: 'PIXY_PREVIOUS' };
  assert.throws(() => validateNames([offline, previous]), /duplicate original key.*environment/);
  assert.throws(() => validateNames([
    { id: 'app.someKey', kind: 'identifier', product: 'one', original: 'old' },
    { id: 'app.some.key', kind: 'identifier', product: 'two', original: 'older' },
  ]), /duplicate Rust constant/);
});

test('renders only product values and escapes control characters for Rust', () => {
  const rendered = renderRust([
    selfTarget,
    { id: 'external.candidate', kind: 'external', product: 'external-candidate', original: 'upstream', evidence: '' },
    table.find(({ id }) => id === 'external.catalogVersionQuery'),
    { id: 'tui.marker', kind: 'marker', product: '\x1b_pixy:c\x07', original: '\x1b_pi:c\x07' },
  ]);
  assert.equal(rendered, [
    'pub const CLI_UPDATE_SELF_TARGET: &str = "pixy";',
    'pub const EXTERNAL_CATALOG_VERSION_QUERY: &str = "pi-version";',
    'pub const TUI_MARKER: &str = "\\u{1b}_pixy:c\\u{7}";',
    '',
  ].join('\n'));
});

test('the generator CLI checks the checked-in output', () => {
  execFileSync(process.execPath, [fileURLToPath(new URL('./generate.mjs', import.meta.url)), '--check']);
});
