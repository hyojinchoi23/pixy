import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const source = join(root, 'packages/coding-agent');
const readJson = (file) => JSON.parse(readFileSync(file, 'utf8'));

test('packages the native executable with Pixy metadata and built-in themes', (t) => {
  const staging = mkdtempSync(join(root, '.pixy-package-test-'));
  t.after(() => rmSync(staging, { force: true, recursive: true }));
  const binary = join(staging, 'stub.exe');
  const output = join(staging, 'package');
  writeFileSync(binary, 'executable');
  execFileSync('bash', ['tools/pixy/package.sh', binary, output], { cwd: root });

  const manifest = readJson(join(output, 'package.json'));
  assert.equal(manifest.name, 'pixy');
  assert.equal(manifest.version, readJson(join(source, 'package.json')).version);
  assert.deepEqual(manifest.bin, { pixy: 'pixy.exe' });
  assert.deepEqual(manifest.pixyConfig, { name: 'pixy', configDir: '.pixy' });
  assert.equal(manifest.repository.url, 'git+https://github.com/hyojinchoi23/pixy.git');
  for (const field of ['dependencies', 'devDependencies', 'scripts', 'main', 'exports']) {
    assert.ok(!Object.hasOwn(manifest, field), field);
  }
  assert.ok(existsSync(join(output, manifest.bin.pixy)));
  assert.deepEqual(readFileSync(join(output, 'README.md')), readFileSync(join(source, 'README.md')));
  for (const name of ['dark.json', 'light.json']) {
    const upstream = readJson(join(source, 'src/modes/interactive/theme', name));
    delete upstream.$schema;
    assert.deepEqual(readJson(join(output, 'theme', name)), upstream);
  }
});
