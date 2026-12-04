import { posix, win32 } from 'node:path';
import table from '../identity/names.json' with { type: 'json' };
import { originalName, productName } from '../identity/names.mjs';

export const activeNames = new Set();
activeNames.add('app.executable');
activeNames.add('app.fallbackExecutable');
activeNames.add('app.displayName');
activeNames.add('app.fallbackDisplayName');
activeNames.add('app.configDir');
activeNames.add('app.fallbackConfigDir');
activeNames.add('app.binKey');
activeNames.add('app.packageName');
activeNames.add('app.packageConfig');
activeNames.add('env.packageDir');
[
  'env.offline',
  'env.selfUpdateCommand',
  'env.skipVersionCheck',
  'env.startupBenchmark',
  'env.timing',
  'env.experimental',
  'env.radiusGateway',
  'env.codemodeMaxWorkers',
  'env.clearOnShrink',
  'env.hardwareCursor',
  'cli.updateSelfTarget',
  'cli.updateTargetsUsage',
  'cli.updateSelfDescription',
  'cli.updateSelfDescriptionLowercase',
  'cli.updateCommand',
  'cli.authCommand',
  'cli.authCredentialsPath',
].forEach((id) => activeNames.add(id));
activeNames.add('env.codingAgent');
activeNames.add('env.sessionId');
activeNames.add('env.sessionFile');
activeNames.add('env.provider');
activeNames.add('env.model');
activeNames.add('env.reasoningLevel');
activeNames.add('env.bashCommand');
activeNames.add('env.shellTestValue');
activeNames.add('cli.aiAgentValue');
activeNames.add('prompt.harness');
activeNames.add('prompt.documentationTitle');
activeNames.add('prompt.documentationReading');
activeNames.add('prompt.sessionEnvironment');
activeNames.add('shell.commandErrorPrefix');
activeNames.add('env.productKeyPattern');
activeNames.add('temp.bashPrefix');
activeNames.add('temp.powershellPrefix');
activeNames.add('temp.outputPrefix');
activeNames.add('env.clipboardOsc52');
activeNames.add('env.programStatus');
activeNames.add('env.tuiEscTimeout');
activeNames.add('env.tuiWriteLog');
activeNames.add('env.hyperlinks');
activeNames.add('env.imageProtocol');
activeNames.add('env.trueColor');
activeNames.add('env.tuiDebug');
activeNames.add('env.tuiDebugRedraw');
activeNames.add('temp.wslClipboardPrefix');
activeNames.add('tui.debugLog');
activeNames.add('tui.crashLog');
activeNames.add('tui.cursorMarker');
activeNames.add('tui.fakeCursorStart');
activeNames.add('tui.fakeCursorEnd');
activeNames.add('env.cacheRetention');
activeNames.add('env.oauthCallbackHost');
activeNames.add('provider.aiVersionConstant');
activeNames.add('cli.aiUsageCommand');
activeNames.add('oauth.chatGptCallbackConflict');
activeNames.add('provider.userAgentShort');
activeNames.add('provider.userAgentVersionPrefix');
activeNames.add('provider.userAgentFunction');
activeNames.add('provider.attributionName');
activeNames.add('provider.attributionDisplayName');
activeNames.add('provider.attributionCategory');
activeNames.add('provider.attributionUrl');
activeNames.add('provider.attributionNameConstant');
activeNames.add('provider.attributionUrlConstant');
activeNames.add('provider.attributionCategoryConstant');
activeNames.add('provider.defaultOriginator');
activeNames.add('oauth.codexOriginator');
activeNames.add('provider.toolLoadCallIdPrefix');
activeNames.add('provider.deferredToolPlaceholder');
activeNames.add('extension.packageManifest');
activeNames.add('extension.manifestType');
activeNames.add('extension.manifestReader');
activeNames.add('extension.manifestModule');
activeNames.add('extension.agentCoreModule');
activeNames.add('extension.aiModule');
activeNames.add('extension.codingAgentModule');
activeNames.add('extension.tuiModule');
activeNames.add('extension.factoryParameter');
activeNames.add('extension.nativeApiField');
activeNames.add('extension.nativeCommandApi');
activeNames.add('extension.bridgeFunction');
activeNames.add('extension.onUsage');
activeNames.add('extension.registerCommandUsage');
activeNames.add('extension.fsUsage');
activeNames.add('extension.httpUsage');
activeNames.add('extension.bridge.prefix');
activeNames.add('extension.bridge.fs.prefix');
activeNames.add('extension.bridge.appendEntry');
activeNames.add('extension.bridge.events.emit');
activeNames.add('extension.bridge.events.on');
activeNames.add('extension.bridge.exec');
activeNames.add('extension.bridge.fs.exists');
activeNames.add('extension.bridge.fs.mkdir');
activeNames.add('extension.bridge.fs.readFile');
activeNames.add('extension.bridge.fs.readdir');
activeNames.add('extension.bridge.fs.rm');
activeNames.add('extension.bridge.fs.stat');
activeNames.add('extension.bridge.fs.writeFile');
activeNames.add('extension.bridge.getActiveTools');
activeNames.add('extension.bridge.getAllTools');
activeNames.add('extension.bridge.getCommands');
activeNames.add('extension.bridge.getFlag');
activeNames.add('extension.bridge.getMcpServers');
activeNames.add('extension.bridge.getSessionName');
activeNames.add('extension.bridge.getSettings');
activeNames.add('extension.bridge.getThinkingLevel');
activeNames.add('extension.bridge.http.fetch');
activeNames.add('extension.bridge.off');
activeNames.add('extension.bridge.on');
activeNames.add('extension.bridge.registerCommand');
activeNames.add('extension.bridge.registerComponentHost');
activeNames.add('extension.bridge.registerEntryRenderer');
activeNames.add('extension.bridge.registerFlag');
activeNames.add('extension.bridge.registerMarkdownTransformer');
activeNames.add('extension.bridge.registerMcpServer');
activeNames.add('extension.bridge.registerMessageRenderer');
activeNames.add('extension.bridge.registerProvider');
activeNames.add('extension.bridge.registerShortcut');
activeNames.add('extension.bridge.registerTool');
activeNames.add('extension.bridge.registerToolRenderer');
activeNames.add('extension.bridge.registerVirtualModel');
activeNames.add('extension.bridge.reportError');
activeNames.add('extension.bridge.sendMessage');
activeNames.add('extension.bridge.sendUserMessage');
activeNames.add('extension.bridge.setActiveTools');
activeNames.add('extension.bridge.setLabel');
activeNames.add('extension.bridge.setModel');
activeNames.add('extension.bridge.setSessionName');
activeNames.add('extension.bridge.setThinkingLevel');
activeNames.add('extension.bridge.unregisterMcpServer');
activeNames.add('extension.bridge.unregisterProvider');
activeNames.add('extension.bridge.unregisterVirtualModel');
activeNames.add('extension.virtualModelApi');
activeNames.add('session.virtualModelState');
activeNames.add('session.memoryScope');
activeNames.add('session.memorySpan');
activeNames.add('session.memoryTrace');
activeNames.add('telemetry.aiBlock');
activeNames.add('telemetry.aiCost');
activeNames.add('telemetry.aiFirstChunk');
activeNames.add('telemetry.aiFirstChunkDuration');
activeNames.add('telemetry.aiPoll');
activeNames.add('telemetry.aiRequest');
activeNames.add('telemetry.aiRequestDuration');
activeNames.add('telemetry.aiTokens');
activeNames.add('export.sidebarWidthStorageKey');
const envInputs = table.filter(({ envRoles }) => envRoles?.includes('input')).map(({ id }) => id);
const nameSlot = /\{(\w+\.\w+)\}/g;

const updateUsage = '{app.executable} update {cli.updateTargetsUsage} [--self|--extensions|--models|--all] [--extension <source>] [--approve|--no-approve] [--force]';
const outputLines = {
  'edge-help.stdout': [
    '  {app.executable} update {cli.updateTargetsUsage}   {cli.updateSelfDescription}, extensions, or model catalogs',
    '  --offline                      Disable startup network operations (same as {env.offline}=1)',
    '  {env.packageDir}                   - Override package directory (for Nix/Guix store paths)',
    '  {env.offline}                       - Disable startup network operations when set to 1/true/yes',
    '  {env.selfUpdateCommand}           - Command {cli.updateCommand} runs to {cli.updateSelfDescriptionLowercase} ({packageName}, {version}, {installSpec})',
    '  {env.shareViewerUrl}              - Base URL for /share command (default: https://pi.dev/session/)',
  ],
  'edge-update-help.stdout': [
    `  ${updateUsage}`,
    '{cli.updateSelfDescription}, installed packages, or model catalogs.',
    '  --self                  {cli.updateSelfDescription} only (default when no target is given)',
    '  --all                   {cli.updateSelfDescription} and installed packages',
    '  --force                 Reinstall {cli.updateSelfTarget} even if the current version is latest',
    '  {app.executable} update                {cli.updateSelfDescription} only',
    '  {app.executable} update --all          {cli.updateSelfDescription} and all extensions',
    '  {app.executable} update {cli.updateSelfTarget}             {cli.updateSelfDescription} only (self works as alias to {cli.updateSelfTarget})',
  ],
  'edge-update-conflict.stderr': [`Usage: ${updateUsage}`],
  'edge-auth-help.stdout': [
    '  {cli.authCommand} login <provider> [--api-key] [--no-browser]',
    '  {cli.authCommand} logout <provider>',
    '  {cli.authCommand} print-api-key [--provider <provider>] [--model <model>]',
    '  {cli.authCommand} print-bearer-token [--provider <provider>] [--model <model>] [--min-expiry <duration>]',
    '  {cli.authCommand} check [--provider <provider>] [--model <model>] [--json] [--credentials] [--no-refresh]',
    'Credentials are stored in {cli.authCredentialsPath}.',
  ],
  'edge-print-benchmark.stderr': ['Error: {env.startupBenchmark} only supports interactive mode'],
};

const systemSections = {
  preamble: ['You are a coding assistant running {prompt.harness}, a coding agent harness. Help users inspect files, run commands, and modify code.'],
  rules: ['- {prompt.sessionEnvironment}'],
  docs: [
    '{prompt.documentationTitle} (read only when the user asks about the harness itself, its SDK, extensions, themes, skills, or TUI):',
    '- When {prompt.documentationReading} or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory',
  ],
};

const liveSystemCase = /^json-(?:(?:openai-completions|openai-responses|anthropic-messages|openai-codex-responses)-(?:hello|tool-bash)|session-openai-completions-hello)$/;
const storedSystemCase = /^(?:json|print)-session-openai-completions-hello$/;
const liveEvent = /^(?:\{"type":"message_(?:start|end)","message":|\{"type":"agent_end","messages":\[)/;
const storedEvent = /^\{"type":"message","id":"\[\.\.\]","parentId":"\[\.\.\]","timestamp":"\[\.\.\]","message":/;
const systemMessage = /^\{"role":"system","content":"","sections":(\{(?:[^"{}]|"(?:[^"\\]|\\.)*")*\})/;

function convertLines(source, templates, active, file) {
  for (const template of templates) {
    if (![...template.matchAll(nameSlot)].some(([, id]) => active.has(id))) continue;
    const before = template.replace(nameSlot, (_, id) => originalName(id));
    const after = template.replace(nameSlot, (_, id) => active.has(id) ? productName(id) : originalName(id));
    if (before === after) continue;
    const lines = source.split(/(\r?\n)/);
    const matches = lines.flatMap((line, index) => line === before ? [index] : []);
    if (matches.length !== 1) throw new Error(`${file}: expected one recorded line: ${before}`);
    lines[matches[0]] = after;
    source = lines.join('');
  }
  return source;
}

function recordedEnvKeys(lines, file) {
  const keys = new Map();
  for (const [index, line] of lines.entries()) {
    if (/^\s*\[/.test(line)) break;
    const match = /^(\s*env\s*\.\s*add\s*\.\s*)("(?:[^"\\]|\\.)*"|'[^']*'|[\w-]+)(?=\s*=)/.exec(line);
    if (!match) continue;
    const [, prefix, token] = match;
    const key = token.startsWith('"') ? JSON.parse(token) : token.replace(/^'|'$/g, '');
    if (keys.has(key)) throw new Error(`${file}: environment key collision: ${key}`);
    keys.set(key, { index, start: prefix.length, end: match[0].length });
  }
  return keys;
}

function convertToml(source, active, file) {
  const lines = source.split(/(\r?\n)/);
  const keys = recordedEnvKeys(lines, file);
  for (const id of envInputs) {
    if (!active.has(id)) continue;
    const before = originalName(id);
    const after = productName(id);
    if (before === after || !keys.has(before)) continue;
    if (keys.has(after)) throw new Error(`${file}: environment key collision: ${after}`);
    const { index, start, end } = keys.get(before);
    lines[index] = lines[index].slice(0, start) + after + lines[index].slice(end);
  }
  const target = 'cli.updateSelfTarget';
  const args = lines.findIndex((line) => /^(?:args\s*=|\s*\[)/.test(line));
  if (active.has(target) && args !== -1) {
    const match = /^(args\s*=\s*\[\s*"update"\s*,\s*)("(?:[^"\\]|\\.)*")(?=\s*[,\]])/.exec(lines[args]);
    if (match && JSON.parse(match[2]) === originalName(target)) {
      lines[args] = match[1] + JSON.stringify(productName(target)) + lines[args].slice(match[0].length);
    }
  }
  return lines.join('');
}

function topLevelKeys(source) {
  JSON.parse(source);
  const keys = [];
  let depth = 0;
  for (const match of source.matchAll(/"(?:[^"\\]|\\.)*"|[{}\[\]]/g)) {
    const [token] = match;
    if (token === '{' || token === '[') depth++;
    if (token === '}' || token === ']') depth--;
    if (depth !== 1 || !token.startsWith('"')) continue;
    const end = match.index + token.length;
    if (/^\s*:/.test(source.slice(end))) keys.push({ key: JSON.parse(token), start: match.index, end });
  }
  return keys;
}

function convertManifest(source, id, file) {
  if (!source.trimStart().startsWith('{')) throw new Error(`${file}: expected a manifest object`);
  const before = originalName(id);
  const after = productName(id);
  const keys = topLevelKeys(source);
  const matches = keys.filter(({ key }) => key === before);
  if (matches.length === 0) return source;
  if (matches.length !== 1 || keys.some(({ key }) => key === after)) {
    throw new Error(`${file}: manifest key collision: ${after}`);
  }
  const [{ start, end }] = matches;
  return source.slice(0, start) + JSON.stringify(after) + source.slice(end);
}

export function packageConfigFixture(caseId, toml, active) {
  if (!active.has('app.packageConfig')) return undefined;
  const lines = toml.split(/\r?\n/);
  const keys = recordedEnvKeys(lines, `${caseId}.toml`);
  const oldKey = keys.get(originalName('env.packageDir'));
  const newKey = keys.get(productName('env.packageDir'));
  if (oldKey && newKey) throw new Error(`${caseId}.toml: environment key collision: ${productName('env.packageDir')}`);
  const assignment = oldKey ?? newKey;
  if (!assignment) return undefined;
  const value = /^\s*=\s*("(?:[^"\\]|\\.)*")\s*(?:#.*)?$/.exec(lines[assignment.index].slice(assignment.end));
  if (!value) return undefined;
  const dir = JSON.parse(value[1]);
  if (!dir || posix.isAbsolute(dir) || win32.isAbsolute(dir) || dir.includes('\\') || dir.split('/').includes('..')) {
    return undefined;
  }
  return posix.join(`${caseId}.in`, dir, 'package.json');
}

export function convertPackageConfig(source, file) {
  return convertManifest(source, 'app.packageConfig', file);
}

function convertSystemMessages(source, event, count, active, file) {
  const selected = Object.entries(systemSections).filter(([, templates]) =>
    templates.some((template) => [...template.matchAll(nameSlot)].some(([, id]) => active.has(id))),
  );
  if (selected.length === 0) return source;
  let found = 0;
  const lines = source.split('\n').map((line) => {
    const prefix = event.exec(line);
    if (!prefix) return line;
    const messageStart = prefix[0].length;
    const message = systemMessage.exec(line.slice(messageStart));
    if (!message) return line;
    found++;
    const [, sections] = message;
    const offset = messageStart + message[0].length - sections.length;
    const needed = new Map(selected);
    let converted = sections;
    for (const { key, end } of topLevelKeys(sections).reverse()) {
      const templates = needed.get(key);
      if (!templates) {
        if (selected.some(([field]) => field === key)) throw new Error(`${file}: duplicate system section: ${key}`);
        continue;
      }
      needed.delete(key);
      const [, separator, raw] = /^(\s*:\s*)("(?:[^"\\]|\\.)*")/.exec(sections.slice(end));
      const text = JSON.parse(raw);
      const value = convertLines(text, templates, active, file);
      if (value === text) continue;
      if (JSON.stringify(text) !== raw) throw new Error(`${file}: unexpected encoding for system section: ${key}`);
      const start = end + separator.length;
      converted = converted.slice(0, start) + JSON.stringify(value) + converted.slice(start + raw.length);
    }
    if (needed.size > 0) throw new Error(`${file}: missing system sections: ${[...needed.keys()].join(', ')}`);
    return line.slice(0, offset) + converted + line.slice(offset + sections.length);
  });
  if (found !== count) throw new Error(`${file}: expected ${count} recorded system messages, found ${found}`);
  return lines.join('\n');
}

export function convertCaseFile(caseId, file, source, active = activeNames) {
  if (active.size === 0) return source;
  if (file === `${caseId}.toml`) return convertToml(source, active, file);
  if (Object.hasOwn(outputLines, file)) return convertLines(source, outputLines[file], active, file);
  if (file === `${caseId}.stdout` && liveSystemCase.test(caseId)) {
    return convertSystemMessages(source, liveEvent, 3, active, file);
  }
  if (file === `${caseId}.out/home/session.jsonl` && storedSystemCase.test(caseId)) {
    return convertSystemMessages(source, storedEvent, 1, active, file);
  }
  if (file === `${caseId}.in/pkg/package.json` && ['edge-install-local', 'edge-update-extension-local'].includes(caseId)
    && active.has('extension.packageManifest')) {
    return convertManifest(source, 'extension.packageManifest', file);
  }
  return source;
}

activeNames.delete('env.skipVersionCheck');
activeNames.add('mcp.clientName');
activeNames.add('mcp.oauthSettingsFunction');
activeNames.add('mcp.oauthProviderFunction');
activeNames.add('mcp.configPath');
activeNames.add('temp.mcpPrefix');
activeNames.add('external.xaiOAuthReferrer');
activeNames.delete('env.radiusGateway');
activeNames.add('app.repositoryUrl');
activeNames.add('oauth.chatGptAgentNameHint');
activeNames.add('provider.userAgentModule');
activeNames.add('cli.configCommand');
activeNames.add('cli.bugReportAudience');
activeNames.add('temp.codemodePrefix');
activeNames.add('windows.nativeQuarantineDir');
activeNames.add('extension.aiApiFile');
activeNames.add('extension.codingAgentApiFile');
activeNames.add('extension.aiApiSource');
activeNames.add('extension.codingAgentApiSource');
