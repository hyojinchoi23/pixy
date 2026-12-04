import { isUtf8 } from 'node:buffer';
import { lstatSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { namePairs, originalName, productName } from './identity/names.mjs';
import { isMain } from './is-main.mjs';

const quote = RegExp.escape;
const word = String.raw`\p{L}\p{N}_`;
const commandId = 'app.fallbackExecutable';
const displayId = 'provider.attributionDisplayName';
const manifestId = 'extension.packageManifest';
const envId = 'env.productKeyPattern';
const pathId = 'app.fallbackConfigDir';
const urlId = 'provider.attributionUrl';
const originalSite = originalName(urlId);
const oldCommand = originalName(commandId);
const oldEnv = originalName(envId).slice(0, -1);
const newEnv = productName(envId).slice(0, -1);
const catalogHost = new URL(originalName('catalog.baseUrl')).hostname;
const catalogQuery = originalName('external.catalogVersionQuery');
const modelCatalog = /\bmodel catalogs?\b/i;
const prefixes = ['distribution.modulePrefix', 'distribution.legacyModulePrefix']
  .map((id) => [originalName(id), productName(id)]);
const modules = new Map(namePairs('packageName'));
modules.set(originalName('extension.codingAgentModule'), productName('extension.codingAgentModule'));
const ambiguous = new Set([oldCommand, originalName('app.displayName'), originalName('app.fallbackDisplayName'), originalName(envId)]);
const exact = new Map(
  ['identifier', 'configKey', 'envKey', 'fileName', 'logName', 'sessionKey', 'telemetryKey'].flatMap(namePairs)
    .filter(([original, product]) => original !== product && !ambiguous.has(original)),
);
const suffix = String.raw`(?![${word}-])`;
const names = new RegExp([
  String.raw`(?<module>(?<![${word}@.-])(?:${prefixes.map(([original]) => quote(original)).join('|')})[a-z][a-z0-9-]*${suffix})`,
  String.raw`(?<env>(?<![${word}])${quote(oldEnv)}(?:[A-Z][A-Z0-9_]*|\*)${suffix})`,
  String.raw`(?<path>(?<![${word}.])${quote(originalName(pathId))}(?=$|[/\\\s"'\x60,;:)\]}]|\.(?![${word}])))`,
  String.raw`(?<key>(?<=["'])${quote(originalName(manifestId))}(?=["']\s*:))`,
  String.raw`(?<display>(?<![${word}@\\.-])${quote(originalName(displayId))})(?![${word}])`,
  String.raw`(?<name>(?<![${word}@\\.-])(?:${[...exact.keys()].sort((a, b) => b.length - a.length).map(quote).join('|')})${suffix})`,
  String.raw`(?<anchor>(?<=\]\((?:[\w./-]+\.md)?#)(?:[\w]+-)*${quote(oldCommand)}(?:-[\w]+)*(?=\)))`,
  String.raw`(?<command>(?<![${word}@\\.-])${quote(oldCommand)}${suffix}(?:\.[a-zA-Z_$][\w$]*)*)`,
  String.raw`(?<site>${quote(originalSite)})(?=$|[\s"'\x60,;)\]}<>])`,
].join('|'), 'gu');

const sections = new Map([
  ['README.md', /^Share your OSS coding agent sessions$/],
  ['docs/cli.md', /^Custom update command$/],
  ['docs/providers.md', /^Radius$/],
  ['docs/quickstart.md', /^(?:1\. Install Pi|Uninstall Pi)$/],
  ['docs/termux.md', /^(?:Install Pi|Pi is not found after installation)$/],
]);

const removedService = new RegExp([
  String.raw`\bPI_(?:RADIUS_GATEWAY|SELF_UPDATE_COMMAND|SHARE_VIEWER_URL|SKIP_VERSION_CHECK)\b`,
  String.raw`\b(?:selfUpdateCommand|sessionShareDestination|Radius)\b|(?<!\w)/share\b|radius\.${quote(catalogHost)}\b`,
  String.raw`\b(?:self-updat(?:e|es|ing)|version notifications?|update check(?:s|er)?)\b`,
  String.raw`\bpi update(?:\x60| (?:--self|self\b|pi\b|--all\b))|\bpi\.dev installer\b|${quote(originalSite)}/install\b`,
  String.raw`\bnpm (?:install|uninstall) -g\b[^\n]*${quote(originalName('app.packageName'))}|\bnix profile (?:upgrade|remove) ${quote(oldCommand)}\b`,
].join('|'), 'i');
const catalogUrl = new RegExp(String.raw`https?://${quote(catalogHost)}(?=$|[\s"'\x60?;,\])])`, 'g');
const httpUrl = /https?:\/\/[^\s"'`<>]+/gi;
const cloneDirectory = /^[ \t]*git clone[ \t]+https?:\/\/[^\s]+\/([\w.-]+?)(?:\.git)?\/?[ \t]*\r?\n([ \t]*cd[ \t]+\1)[ \t]*$/gmd;
const externalText = new RegExp([
  String.raw`(?<![\w/])${quote(catalogHost)}(?![\w./-])`,
  String.raw`(?<![\w-])${quote(catalogQuery)}(?![\w-])`,
  String.raw`github:(?:earendil-works|mariozechner|badlogic)/pi(?=/|[\s"'\x60)\]]|$)`,
  String.raw`(?<=quickstart\.md)#1-install-${quote(oldCommand)}(?=\))`,
  String.raw`\bRaspberry Pi\b`,
].join('|'), 'g');

function protectedRanges(path, source) {
  const ranges = [];
  const section = sections.get(path);
  if (section) {
    const headings = [...source.matchAll(/^(#{1,6}) (.+)$/gm)];
    for (const [index, heading] of headings.entries()) {
      if (!section.test(heading[2])) continue;
      const end = headings.slice(index + 1).find((next) => next[1].length <= heading[1].length);
      ranges.push([heading.index, end?.index ?? source.length]);
    }
  }
  if (path.endsWith('.md')) {
    for (const match of source.matchAll(/^.+$/gm)) {
      if (removedService.test(match[0])) {
        for (const sentence of match[0].matchAll(/.+?(?:[.!?](?=[ \t]+[A-Z])|$)/g)) {
          if (!removedService.test(sentence[0])) continue;
          const start = match.index + sentence.index;
          ranges.push([start, start + sentence[0].length]);
        }
      } else if (modelCatalog.test(match[0])) {
        for (const url of match[0].matchAll(catalogUrl)) {
          ranges.push([match.index + url.index, match.index + url.index + url[0].length]);
        }
      } else if (/\bversion checks?\b/i.test(match[0])) {
        ranges.push([match.index, match.index + match[0].length]);
      }
    }
  }
  if (path === 'README.md') {
    for (const clone of source.matchAll(cloneDirectory)) ranges.push(clone.indices[2]);
  }
  for (const match of source.matchAll(httpUrl)) {
    if (match[0].replace(/[,;)\]}]+$/, '') === originalSite) continue;
    ranges.push([match.index, match.index + match[0].length]);
  }
  for (const match of source.matchAll(externalText)) ranges.push([match.index, match.index + match[0].length]);
  return ranges.sort(([left], [right]) => left - right);
}

export function mapPackageDoc(path, source, map, protect = (text) => text) {
  let output = '';
  let offset = 0;
  for (const [start, end] of protectedRanges(path, source)) {
    if (end <= offset) continue;
    if (start > offset) output += map(source.slice(offset, start));
    output += protect(source.slice(Math.max(offset, start), end));
    offset = end;
  }
  return output + map(source.slice(offset));
}

export function packageDocNameMatches(source) {
  return source.matchAll(names);
}

export function convertPackageDoc(path, source) {
  return mapPackageDoc(path, source, (text) => text.replace(names, (_token, ...args) => {
    const { module, env, path, key, display, name, anchor, command, site } = args.at(-1);
    if (module) {
      const [original, product] = prefixes.find(([prefix]) => module.startsWith(prefix));
      const suffix = module.slice(original.length);
      return modules.get(prefixes[0][0] + suffix) ?? product + suffix;
    }
    if (env) return exact.get(env) ?? newEnv + env.slice(oldEnv.length);
    if (path) return productName(pathId);
    if (key) return productName(manifestId);
    if (display) return productName(displayId);
    if (name) return exact.get(name);
    if (anchor) return anchor.split('-').map((part) => part === oldCommand ? productName(commandId) : part).join('-');
    if (site) return productName(urlId);
    return productName(commandId) + command.slice(oldCommand.length);
  }));
}

export function isPackageDoc(path) {
  return /^(?:docs\/|examples\/|README\.md$|CHANGELOG\.md$)/.test(path);
}

function writeEntry(source, output, path) {
  const input = join(source, path);
  const target = join(output, path);
  const stat = lstatSync(input);
  if (stat.isSymbolicLink()) throw new Error(`cannot package a symbolic link: ${input}`);
  if (stat.isDirectory()) {
    mkdirSync(target, { recursive: true });
    for (const entry of readdirSync(input)) writeEntry(source, output, path + '/' + entry);
    return;
  }
  const data = readFileSync(input);
  mkdirSync(dirname(target), { recursive: true });
  const content = isUtf8(data) && !data.includes(0) ? convertPackageDoc(path, data.toString('utf8')) : data;
  writeFileSync(target, content, { mode: stat.mode });
}

if (isMain(import.meta.url)) {
  const [source, output] = process.argv.slice(2);
  for (const path of ['docs', 'examples', 'README.md', 'CHANGELOG.md']) writeEntry(source, output, path);
}
