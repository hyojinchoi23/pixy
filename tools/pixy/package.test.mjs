import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { productName } from './identity/names.mjs';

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
  assert.match(readFileSync(join(output, 'README.md'), 'utf8'), /^# Pixy$/m);
  assert.match(readFileSync(join(output, 'CHANGELOG.md'), 'utf8'), /\bPixy\b/);
  assert.match(readFileSync(join(output, 'docs/packages.md'), 'utf8'), /"pixy":\s*\{/);
  for (const name of ['dark.json', 'light.json']) {
    const upstream = readJson(join(source, 'src/modes/interactive/theme', name));
    delete upstream.$schema;
    assert.deepEqual(readJson(join(output, 'theme', name)), upstream);
  }
});

test('ships hello with imports from the Pixy host', (t) => {
  const staging = mkdtempSync(join(root, '.pixy-package-test-'));
  t.after(() => rmSync(staging, { force: true, recursive: true }));
  const binary = join(staging, 'stub');
  const output = join(staging, 'package');
  writeFileSync(binary, '');
  execFileSync('bash', ['tools/pixy/package.sh', binary, output], { cwd: root });

  const loader = readFileSync(join(root, 'crates/core/src/core/resource_loader.rs'), 'utf8');
  const [, entries] = loader.match(/const HOST_PROVIDED_EXTENSION_PACKAGES: [^=]+ = \[([^\]]+)\];/);
  const hostModules = new Set(entries.trim().split(/,\s*/).filter(Boolean).map((entry) => {
    if (entry.startsWith('"')) return JSON.parse(entry);
    const [, name] = entry.match(/^EXTENSION_(\w+)_MODULE$/);
    const words = name.toLowerCase().split('_');
    const id = words[0] + words.slice(1).map((word) => word[0].toUpperCase() + word.slice(1)).join('');
    return productName(`extension.${id}Module`);
  }));
  const hello = readFileSync(join(output, 'examples/extensions/hello.ts'), 'utf8');
  const imports = [...hello.matchAll(/^\s*import\s+(?:[^;]*?\bfrom\s+)?["']([^"']+)["']/gm)].map((match) => match[1]);
  assert.deepEqual(imports.sort(), [productName('extension.aiModule'), productName('extension.codingAgentModule')].sort());
  for (const specifier of imports) assert.ok(hostModules.has(specifier), specifier);
});
