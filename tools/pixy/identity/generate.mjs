import { readFileSync, writeFileSync } from 'node:fs';
import table from './names.json' with { type: 'json' };
import { isMain } from '../is-main.mjs';

const outputPath = new URL('../../../crates/identity/src/lib.rs', import.meta.url);
const keyScopes = new Map([
  ['envKey', 'environment'],
  ['cliTarget', 'update targets'],
  ['configKey', 'package.json'],
  ['manifestKey', 'package.json'],
  ['manifestBin', 'package.json bin'],
  ['sessionKey', 'session keys'],
  ['bridgeTag', 'extension bridge tags'],
  ['telemetryKey', 'AI telemetry keys'],
  ['marker', 'TUI cursor markers'],
]);
const kinds = new Set([
  ...keyScopes.keys(), 'cliName', 'packageName', 'envValue', 'headerValue', 'oauthValue',
  'identifier', 'message', 'fileName', 'logName', 'path', 'url', 'external',
]);
const envRoles = new Set(['input', 'cliOutput', 'childSessionMetadata']);
const idPattern = /^[a-z][a-zA-Z0-9]*(?:\.[a-z][a-zA-Z0-9]*)+$/;
const envKeyPattern = /^[A-Z][A-Z0-9_]*$/;

function rustName(id) {
  return id.replaceAll('.', '_').replace(/([a-z0-9])([A-Z])/g, '$1_$2').toUpperCase();
}

function emitsRustConstant({ kind, evidence }) {
  return kind !== 'external' || Boolean(evidence.trim());
}

function unique(seen, value, label, id) {
  if (seen.has(value)) throw new Error('duplicate ' + label + ' ' + JSON.stringify(value) + ' at ' + id);
  seen.add(value);
}

export function validateNames(entries) {
  if (!Array.isArray(entries) || entries.length === 0) throw new Error('identity table must be a nonempty array');

  const ids = new Set();
  const constants = new Set();
  const boundaries = new Map();
  for (const entry of entries) {
    if (!entry || typeof entry.id !== 'string' || !idPattern.test(entry.id)) {
      throw new Error('invalid identity ID: ' + JSON.stringify(entry?.id));
    }
    const { id, kind, product, original } = entry;
    unique(ids, id, 'identity ID', id);
    if (!kinds.has(kind)) throw new Error(id + ' has an unknown kind: ' + kind);

    const fields = ['id', 'kind', 'product', 'original'];
    for (const field of ['product', 'original']) {
      if (typeof entry[field] !== 'string' || !entry[field] || !entry[field].isWellFormed()) {
        throw new Error(id + ' requires a nonempty Unicode string for ' + field);
      }
    }
    if (kind === 'envKey') {
      fields.push('envRoles');
      if (![product, original].every((key) => envKeyPattern.test(key))) {
        throw new Error(id + ' has an invalid environment key');
      }
      const roles = entry.envRoles;
      if (!Array.isArray(roles) || roles.length === 0 || new Set(roles).size !== roles.length
        || !roles.every((role) => envRoles.has(role))) {
        throw new Error(id + ' requires distinct, known envRoles');
      }
    }
    if (kind === 'external') {
      fields.push('evidence');
      if (typeof entry.evidence !== 'string') throw new Error(id + ' requires an evidence field');
    }
    if (emitsRustConstant(entry)) unique(constants, rustName(id), 'Rust constant', id);
    if (Object.keys(entry).some((field) => !fields.includes(field))) {
      throw new Error(id + ' has an unexpected field');
    }

    const scope = keyScopes.get(kind);
    if (scope) {
      if (!boundaries.has(scope)) boundaries.set(scope, { product: new Set(), original: new Set() });
      const keys = boundaries.get(scope);
      unique(keys.product, product, 'product key in ' + scope, id);
      unique(keys.original, original, 'original key in ' + scope, id);
    }
  }
}

function rustString(value) {
  const escaped = value.replace(/["\\\p{Cc}\p{Zl}\p{Zp}]/gu, (character) => {
    if (character === '"' || character === '\\') return '\\' + character;
    return '\\u{' + character.codePointAt(0).toString(16) + '}';
  });
  return '"' + escaped + '"';
}

export function renderRust(entries) {
  validateNames(entries);
  const constants = entries.filter(emitsRustConstant).map(({ id, product }) => {
    const declaration = 'pub const ' + rustName(id) + ': &str =';
    const literal = rustString(product) + ';';
    const separator = declaration.length + 1 + literal.length > 100 ? '\n    ' : ' ';
    return declaration + separator + literal + '\n';
  }).join('');
  const bridgeTags = entries.filter(({ id, kind }) => kind === 'bridgeTag' && !id.endsWith('.prefix')).map(({ id }) => {
    const key = rustString(id.slice('extension.bridge.'.length));
    const constant = rustName(id);
    const inline = `(${key}, ${constant})`;
    return inline.length <= 60 ? `    ${inline},` : `    (\n        ${key},\n        ${constant},\n    ),`;
  });
  const bridgeTable = bridgeTags.length === 0 ? '' : `
pub const EXTENSION_BRIDGE_TAGS: &[(&str, &str)] = &[
${bridgeTags.join('\n')}
];
`;
  const envKeys = entries.filter(({ kind }) => kind === 'envKey').map(({ id }) => {
    const name = id.slice('env.'.length);
    return [name[0].toUpperCase() + name.slice(1), rustName(id)];
  });
  if (envKeys.length === 0) return constants + bridgeTable;
  const variants = envKeys.map(([variant]) => `    ${variant},`).join('\n');
  const keyNames = envKeys.map(([variant, constant]) => `            Self::${variant} => ${constant},`).join('\n');
  return `pub mod product_env;\n\npub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");\n\n${constants}${bridgeTable}\n#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnvKey {
${variants}
}

impl EnvKey {
    pub const fn name(self) -> &'static str {
        match self {
${keyNames}
        }
    }
}
`;
}

if (isMain(import.meta.url)) {
  try {
    const args = process.argv.slice(2);
    if (args.length > 1 || (args.length === 1 && args[0] !== '--check')) {
      throw new Error('usage: node tools/pixy/identity/generate.mjs [--check]');
    }
    const rendered = renderRust(table);
    if (args.length === 0) {
      writeFileSync(outputPath, rendered);
    } else if (readFileSync(outputPath, 'utf8') !== rendered) {
      throw new Error('stale Rust identity module; run node tools/pixy/identity/generate.mjs');
    }
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
