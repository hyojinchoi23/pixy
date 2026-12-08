import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, cpSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';
import { deriveApprovedDifference, localHtmlFile } from './approved-differences.mjs';
import { activeNames, convertCaseFile, convertPackageConfig, packageConfigFixture } from './rename.mjs';
import { applySelfUpdateRemoval } from './self-update-removal.mjs';

const appCases = join('tests', 'pi-parity', 'app-cases');
const rustAnythingAppCases = join('rust', 'app-cases');
const reports = new Set(['drift-report.md', 'replay-report.md']);
const digestExtensions = ['toml', 'stdin', 'stdout', 'stderr', 'removed', 'effects', 'body', 'in', 'out'];

function caseDigest(cases, id) {
  const hash = createHash('sha256');
  const length = Buffer.alloc(8);
  function hashField(value) {
    length.writeBigUInt64LE(BigInt(value.length));
    hash.update(length).update(value);
  }
  function hashPath(path, label) {
    const stat = lstatSync(path, { throwIfNoEntry: false });
    if (stat?.isDirectory()) {
      const entries = readdirSync(path, { encoding: 'buffer' }).sort(Buffer.compare);
      for (const entry of entries) {
        const name = entry.toString('utf8');
        hashPath(join(path, name), `${label}/${name}`);
      }
    } else if (stat?.isFile()) {
      hashField(Buffer.from(label));
      hashField(readFileSync(path));
    }
  }
  for (const ext of digestExtensions) hashPath(join(cases, `${id}.${ext}`), ext);
  return hash.digest('hex');
}

const environmentWildcard = '<environment>\\nDate: [..]\\n</environment>';

export function stageCases(root, stagedRoot, { pixy = false, active = activeNames } = {}) {
  const source = join(root, appCases);
  const destination = join(stagedRoot, rustAnythingAppCases);
  cpSync(source, destination, {
    recursive: true,
    filter(path) {
      if (dirname(path) === source && reports.has(basename(path))) return false;
      const stat = lstatSync(path);
      if (!stat.isFile() && !stat.isDirectory()) throw new Error(`unexpected app fixture type: ${path}`);
      return true;
    },
  });
  const metadata = JSON.parse(readFileSync(join(destination, 'rust-anything.json'), 'utf8'));
  const ids = readdirSync(destination).filter((file) => file.endsWith('.toml')).map((file) => file.slice(0, -5));
  if (JSON.stringify(ids.sort()) !== JSON.stringify([...metadata.recorded].sort())) {
    throw new Error('app case TOML IDs differ from rust-anything.json');
  }
  const ledgerPath = join(destination, 'rust-anything.cases.json');
  const ledger = JSON.parse(readFileSync(ledgerPath, 'utf8'));
  for (const id of ids) {
    if (!Object.hasOwn(ledger.cases, id)) throw new Error(`missing original recording digest: ${id}`);
    const actual = caseDigest(destination, id);
    const expected = ledger.cases[id].digest;
    if (actual !== expected) throw new Error(`original recording digest mismatch: ${id} (expected ${expected}, got ${actual})`);
  }
  if (!pixy) return destination;

  let ledgerChanged = false;
  for (const id of ids) {
    const toml = `${id}.toml`;
    const config = packageConfigFixture(id, readFileSync(join(destination, toml), 'utf8'), active);
    const files = new Set([toml, `${id}.stdout`, `${id}.stderr`, `${id}.in/pkg/package.json`, `${id}.out/home/session.jsonl`]);
    if (config) files.add(config);
    if (id === 'edge-export') files.add(localHtmlFile);
    const settings = join(destination, `${id}.in`, 'home', '.pixy', 'agent', 'settings.json');
    let caseChanged = false;
    if (/^(?:edge-)?(?:print|json|rpc)-/.test(id) && existsSync(settings)) {
      const recorded = JSON.parse(readFileSync(settings, 'utf8'));
      const compatible = { ...recorded, toolMode: 'direct' };
      writeFileSync(settings, JSON.stringify(compatible, null, 2) + '\n');
      caseChanged = true;
    }
    for (const file of files) {
      const path = join(destination, file);
      if (!existsSync(path)) continue;
      const original = readFileSync(path, 'utf8');
      let converted = convertCaseFile(id, file, original, active);
      converted = deriveApprovedDifference(file, converted, active);
      converted = applySelfUpdateRemoval(file, converted, active);
      if (file === config) converted = convertPackageConfig(converted, file);
      if (converted === original) continue;
      writeFileSync(path, converted);
      caseChanged = true;
      if (file === `${id}.stdout` && converted.includes(environmentWildcard) && !ledger.cases[id].wild.includes('stdout')) {
        ledger.cases[id].wild = [...ledger.cases[id].wild, 'stdout'];
      }
    }
    if (!caseChanged) continue;
    ledger.cases[id].digest = caseDigest(destination, id);
    ledgerChanged = true;
  }
  if (ledgerChanged) writeFileSync(ledgerPath, JSON.stringify(ledger, null, 2) + '\n');
  return destination;
}

export function stageRecording(root, stagedRoot) {
  stageOriginal(root, stagedRoot);
  const source = join(root, appCases);
  const destination = join(stagedRoot, rustAnythingAppCases);
  mkdirSync(source, { recursive: true });
  mkdirSync(dirname(destination), { recursive: true });
  symlinkSync(source, destination, 'dir');
}

export function stageOriginal(root, stagedRoot) {
  const bundle = join('packages', 'coding-agent', 'dist');
  if (!existsSync(join(root, bundle, 'bundle', 'cli.js'))) {
    throw new Error('original bundle is missing at packages/coding-agent/dist/bundle/cli.js');
  }
  const docs = execFileSync('git', [
    'ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', '*.md', '*.markdown', '*.sh',
    ':(glob)**/docs/**', ':(glob,exclude)**/node_modules/**', ':(glob,exclude)**/target/**',
    ':(glob,exclude)**/build/**', ':(glob,exclude)**/dist/**', ':(exclude)tests/pi-parity',
  ], { cwd: root, encoding: 'utf8' });
  for (const file of new Set(docs.split('\0').filter(Boolean))) {
    const source = join(root, file);
    if (!lstatSync(source, { throwIfNoEntry: false })?.isFile()) continue;
    const destination = join(stagedRoot, file);
    mkdirSync(dirname(destination), { recursive: true });
    copyFileSync(source, destination);
  }
  const stagedBundle = join(stagedRoot, bundle);
  mkdirSync(dirname(stagedBundle), { recursive: true });
  symlinkSync(join(root, bundle), stagedBundle, 'dir');
}
