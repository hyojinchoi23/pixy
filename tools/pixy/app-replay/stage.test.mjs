import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { stageCases } from './stage.mjs';

test('stages the same case IDs and derives only the changed copy', (t) => {
  const work = mkdtempSync(join(tmpdir(), 'pixy-app-replay-test-'));
  t.after(() => rmSync(work, { recursive: true }));
  const root = join(work, 'source');
  const source = join(root, 'rust', 'app-cases');
  const benchmark = 'edge-print-benchmark';
  const cases = [benchmark, 'untouched'];
  const ledger = {
    cases: {
      [benchmark]: { digest: 'benchmark-digest', wild: [] },
      untouched: { digest: 'untouched-digest', wild: ['file output'] },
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
  assert.deepEqual(JSON.parse(readFileSync(join(derived, 'rust-anything.cases.json'), 'utf8')).cases, { untouched: ledger.cases.untouched });
  assert.equal(readFileSync(join(source, `${benchmark}.toml`), 'utf8'), input);
});
