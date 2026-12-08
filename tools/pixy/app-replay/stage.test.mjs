import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { deriveApprovedDifference, localHtmlFile } from './approved-differences.mjs';
import { stageCases, stageOriginal } from './stage.mjs';

test('stages tracked and new documentation inputs and excludes build output', (t) => {
  const work = mkdtempSync(join(tmpdir(), 'pixy-app-replay-test-'));
  t.after(() => rmSync(work, { recursive: true }));
  const root = join(work, 'source');
  const staged = join(work, 'staged');
  const bundle = 'packages/coding-agent/dist';
  for (const [name, value] of Object.entries({
    '.gitignore': 'ignored.json\n',
    'README.md': 'Example commands\n',
    'docs/example.json': '{"type":"get_state"}\n',
    'docs/ignored.json': '{}\n',
    'docs/node_modules/generated.md': '',
    'docs/target/generated.md': '',
    'docs/build/generated.md': '',
    'docs/dist/generated.md': '',
    'tests/pi-parity/app-cases/example.in/README.md': '',
    'packages/coding-agent/docs/rpc.md': 'pixy --mode rpc < example.json\n',
    'packages/coding-agent/docs/example.json': '{"type":"get_messages"}\n',
    [`${bundle}/bundle/cli.js`]: '',
  })) {
    const file = join(root, name);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, value);
  }
  execFileSync('git', ['init', '-q'], { cwd: root });
  execFileSync('git', ['add', '--', 'docs/example.json', 'docs/target/generated.md'], { cwd: root });
  stageOriginal(root, staged);
  for (const file of ['README.md', 'docs/example.json', 'packages/coding-agent/docs/rpc.md', 'packages/coding-agent/docs/example.json']) {
    assert.deepEqual(readFileSync(join(staged, file)), readFileSync(join(root, file)), file);
  }
  for (const file of ['docs/ignored.json', 'docs/node_modules', 'docs/target', 'docs/build', 'docs/dist', 'tests/pi-parity']) {
    assert.equal(existsSync(join(staged, file)), false, file);
  }
  assert.equal(lstatSync(join(staged, bundle)).isSymbolicLink(), true);
});

test('stages the same case IDs and derives only the changed copy', (t) => {
  const work = mkdtempSync(join(tmpdir(), 'pixy-app-replay-test-'));
  t.after(() => rmSync(work, { recursive: true }));
  const root = join(work, 'source');
  const source = join(root, 'tests', 'pi-parity', 'app-cases');
  const benchmark = 'edge-print-benchmark';
  const cases = [benchmark, 'untouched'];
  const ledger = {
    cases: {
      [benchmark]: { digest: 'f3d04a68d2d977a204d8543eb4f9d8382d8ae5857f6a1321703de5de1756f8d8', wild: ['file output'] },
      untouched: { digest: '8f1e363afb126ec856a17f005538867e5826170c752a74a54be50328a9f42fae', wild: ['file output'] },
    },
  };
  const input = 'env.add.PI_STARTUP_BENCHMARK = "1"\nenv.add.PI_PACKAGE_DIR = "assets"\nstatus.code = 1\n';
  const packageJson = '{"name":"piConfig","piConfig":{"name":"pixy"},"elsewhere":{"piConfig":true}}';
  for (const [name, value] of Object.entries({
    'rust-anything.json': JSON.stringify({ recorded: cases }),
    'rust-anything.cases.json': JSON.stringify(ledger),
    [`${benchmark}.toml`]: input,
    [`${benchmark}.stderr`]: 'Error: PI_STARTUP_BENCHMARK only supports interactive mode\n',
    [`${benchmark}.in/assets/package.json`]: packageJson,
    [`${benchmark}.in/package.json`]: packageJson,
    [`${benchmark}.out/output`]: 'a [..] b\n',
    'untouched.toml': 'status.code = 0\n',
    'untouched.out/output': 'a [..] b\n',
    'replay-report.md': 'previous report',
  })) {
    const file = join(source, name);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, value);
  }
  const original = stageCases(root, join(work, 'original'));
  const baseline = stageCases(root, join(work, 'baseline'), { pixy: true, active: new Set() });
  for (const staged of [original, baseline]) {
    assert.equal(readFileSync(join(staged, `${benchmark}.toml`), 'utf8'), input);
    assert.equal(readFileSync(join(staged, 'rust-anything.cases.json'), 'utf8'), JSON.stringify(ledger));
    assert.equal(existsSync(join(staged, 'replay-report.md')), false);
  }
  const current = stageCases(root, join(work, 'current'), { pixy: true });
  assert.match(readFileSync(join(current, `${benchmark}.toml`), 'utf8'), /^env\.add\.PIXY_STARTUP_BENCHMARK = "1"$/m);
  assert.equal(readFileSync(join(current, `${benchmark}.stderr`), 'utf8'), 'Error: PIXY_STARTUP_BENCHMARK only supports interactive mode\n');
  const derived = stageCases(root, join(work, 'derived'), {
    pixy: true,
    active: new Set(['env.startupBenchmark', 'env.packageDir', 'app.packageConfig']),
  });
  assert.equal(readFileSync(join(derived, `${benchmark}.toml`), 'utf8'), 'env.add.PIXY_STARTUP_BENCHMARK = "1"\nenv.add.PIXY_PACKAGE_DIR = "assets"\nstatus.code = 1\n');
  assert.equal(readFileSync(join(derived, `${benchmark}.stderr`), 'utf8'), 'Error: PIXY_STARTUP_BENCHMARK only supports interactive mode\n');
  assert.equal(readFileSync(join(derived, 'rust-anything.json'), 'utf8'), JSON.stringify({ recorded: cases }));
  assert.equal(readFileSync(join(derived, `${benchmark}.in/assets/package.json`), 'utf8'), packageJson.replace('"piConfig":{', '"pixyConfig":{'));
  assert.equal(readFileSync(join(derived, `${benchmark}.in/package.json`), 'utf8'), packageJson);
  assert.equal(readFileSync(join(derived, 'untouched.out/output'), 'utf8'), 'a [..] b\n');
  assert.deepEqual(JSON.parse(readFileSync(join(derived, 'rust-anything.cases.json'), 'utf8')).cases, {
    [benchmark]: { digest: 'd0857f4bc3761c5d18b1902165c4e6d10548c55b8cf9669e70d4101057cc8c56', wild: ['file output'] },
    untouched: ledger.cases.untouched,
  });
  assert.equal(readFileSync(join(source, `${benchmark}.toml`), 'utf8'), input);

  const ledgerPath = join(source, 'rust-anything.cases.json');
  writeFileSync(ledgerPath, JSON.stringify({ cases: { [benchmark]: ledger.cases[benchmark] } }));
  for (const pixy of [false, true]) {
    assert.throws(
      () => stageCases(root, join(work, `missing-${pixy}`), { pixy }),
      /missing original recording digest: untouched/,
    );
  }

  writeFileSync(ledgerPath, JSON.stringify(ledger));
  writeFileSync(join(source, `${benchmark}.toml`), input + '\n');
  for (const pixy of [false, true]) {
    const staged = join(work, `edited-${pixy}`);
    assert.throws(() => stageCases(root, staged, { pixy }), /original recording digest mismatch: edge-print-benchmark/);
    assert.equal(readFileSync(join(staged, 'rust', 'app-cases', `${benchmark}.toml`), 'utf8'), input + '\n');
  }
});

test('stages Pi tool settings only for Pixy replay', (t) => {
  const work = mkdtempSync(join(tmpdir(), 'pixy-app-replay-test-'));
  t.after(() => rmSync(work, { recursive: true, force: true }));
  const root = fileURLToPath(new URL('../../../', import.meta.url));
  const original = stageCases(root, join(work, 'original'));
  const pixy = stageCases(root, join(work, 'pixy'), { pixy: true, active: new Set() });
  const id = 'json-openai-completions-hello';
  const path = join(`${id}.in`, 'home', '.pixy', 'agent', 'settings.json');
  const recorded = JSON.parse(readFileSync(join(original, path), 'utf8'));
  assert.deepEqual(recorded, { transport: 'sse' });
  assert.deepEqual(JSON.parse(readFileSync(join(pixy, path), 'utf8')), {
    ...recorded,
    toolMode: 'direct',
  });
  const withoutApproved = readFileSync(join(pixy, `${id}.stdout`), 'utf8')
    .replaceAll(',"environment":"<environment>\\nDate: [..]\\n</environment>"', '')
    .replaceAll('\\nRuns on [..]"', '"');
  assert.equal(withoutApproved, readFileSync(join(original, `${id}.stdout`), 'utf8'));
  const updateSettings = join('edge-update-extension-local.in', 'home', '.pixy', 'agent', 'settings.json');
  assert.deepEqual(readFileSync(join(pixy, updateSettings)), readFileSync(join(original, updateSettings)));
});

test('stages the approved differences for help and local HTML only for Pixy', (t) => {
  const work = mkdtempSync(join(tmpdir(), 'pixy-app-replay-test-'));
  t.after(() => rmSync(work, { recursive: true }));
  const root = fileURLToPath(new URL('../../../', import.meta.url));
  const original = stageCases(root, join(work, 'original'));
  const pixy = stageCases(root, join(work, 'pixy'), { pixy: true });
  const helpFile = 'edge-help.stdout';
  const help = readFileSync(join(original, helpFile), 'utf8');
  assert.match(help, /^  PI_SHARE_VIEWER_URL /m);
  assert.match(help, /# Add codemode to the default tools\n  pixy --tools \+codemode/);
  const pixyHelp = readFileSync(join(pixy, helpFile), 'utf8');
  assert.doesNotMatch(pixyHelp, /SHARE_VIEWER_URL|\/share command/);
  assert.match(pixyHelp, /--export <file> \[output\]/);
  assert.match(pixyHelp, /# Restore the four direct tools\n  pixy --tools read,bash,edit,write/);
  assert.throws(() => deriveApprovedDifference(helpFile, pixyHelp, new Set()), /ADR-073/);

  const originalHtml = readFileSync(join(original, localHtmlFile), 'utf8');
  const localHtml = readFileSync(join(pixy, localHtmlFile), 'utf8');
  assert.match(originalHtml, /pi-share-base-url/);
  assert.doesNotMatch(localHtml, /pi-share-base-url|pi-url-params|gistId/);
  assert.match(localHtml, /pixy-export:v1:sidebar-width/);
  assert.match(localHtml, /copyToClipboard\(buildLocalMessageUrl\(entryId\), btn\)/);
  const recordedData = /<script id="session-data"[^>]*>[^<]+<\/script>/;
  assert.match(originalHtml, recordedData);
  assert.equal(localHtml.match(recordedData)[0], originalHtml.match(recordedData)[0]);
});

test('stages the Pixy version while preserving the original version for drift', (t) => {
  const work = mkdtempSync(join(tmpdir(), 'pixy-app-replay-test-'));
  t.after(() => rmSync(work, { recursive: true }));
  const root = fileURLToPath(new URL('../../../', import.meta.url));
  const original = stageCases(root, join(work, 'original'));
  const pixy = stageCases(root, join(work, 'pixy'), { pixy: true, active: new Set() });
  const file = 'edge-version.stdout';
  assert.equal(readFileSync(join(original, file), 'utf8'), '1.8.0\n');
  assert.equal(readFileSync(join(pixy, file), 'utf8'), '0.1.0\n');
  assert.throws(() => deriveApprovedDifference(file, '1.8.0\nextra\n', new Set()), /ADR-075/);
});

test('omits only Radius from the recorded provider list and removes its help example', (t) => {
  const work = mkdtempSync(join(tmpdir(), 'pixy-app-replay-test-'));
  t.after(() => rmSync(work, { recursive: true }));
  const root = fileURLToPath(new URL('../../../', import.meta.url));
  const original = stageCases(root, join(work, 'original'));
  const pixy = stageCases(root, join(work, 'pixy'), { pixy: true });
  const file = 'edge-auth-login-unknown.stderr';
  const recorded = readFileSync(join(original, file), 'utf8');
  const derived = readFileSync(join(pixy, file), 'utf8');
  assert.notEqual(derived, recorded);
  assert.equal(derived, recorded.replace(', radius, ', ', '));
  const input = 'edge-auth-login-unknown.toml';
  const recordedInput = readFileSync(join(original, input), 'utf8');
  assert.match(recordedInput, /^status\.code = 1$/m);
  assert.equal(readFileSync(join(pixy, input), 'utf8'), recordedInput);
  assert.throws(
    () => deriveApprovedDifference(file, recorded.replace('openai, openai-codex', 'openai-codex, openai'), new Set()),
    /ADR-073/,
  );
  assert.throws(() => deriveApprovedDifference(file, derived, new Set()), /ADR-073/);
  assert.doesNotMatch(readFileSync(join(pixy, 'edge-help.stdout'), 'utf8'), /mcp__radius__|Codemode with only the tools of one MCP server/);
});
