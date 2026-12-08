import { appVersion } from '../identity/app-version.mjs';
import { originalName, productName } from '../identity/names.mjs';

export const localHtmlFile = 'edge-export.out/home/exported-session.html';
const sidebarWidth = 'export.sidebarWidthStorageKey';

function replaceOnce(source, before, after, file, adr = 'ADR-073') {
  const position = source.indexOf(before);
  if (position === -1 || source.indexOf(before, position + before.length) !== -1) {
    throw new Error(`${file}: ${adr} expected one occurrence of ${JSON.stringify(before)}`);
  }
  return source.slice(0, position) + after + source.slice(position + before.length);
}

const originalLoginProviders = [
  'amazon-bedrock', 'ant-ling', 'anthropic', 'azure', 'baseten',
  'cerebras', 'cloudflare-ai-gateway', 'cloudflare-workers-ai', 'deepseek', 'fireworks',
  'github-copilot', 'google', 'google-vertex', 'groq', 'huggingface',
  'kimi-coding', 'meta', 'minimax', 'minimax-cn', 'mistral',
  'mock', 'moonshotai', 'moonshotai-cn', 'nvidia', 'openai',
  'openai-codex', 'opencode', 'opencode-go', 'openrouter', 'qwen-token-plan',
  'qwen-token-plan-cn', 'qwen-token-plan-individual', 'qwen-token-plan-individual-cn', 'radius', 'together',
  'typesafe', 'vercel-ai-gateway', 'xai', 'xiaomi', 'xiaomi-token-plan-ams',
  'xiaomi-token-plan-cn', 'xiaomi-token-plan-sgp', 'zai', 'zai-coding-cn',
];
const radiusToolExample = `  # Codemode with only the tools of one MCP server\n  ${originalName('app.executable')} --tools read,bash,codemode,'mcp__radius__*'\n\n`;

const shareHelp = '  PI_SHARE_VIEWER_URL              - Base URL for /share command (default: https://pi.dev/session/)\n';
const injectedQuery = [
  "      // Check for injected params (when loaded in iframe via srcdoc) or use window.location",
  "      const injectedParams = document.querySelector('meta[name=\"pi-url-params\"]');",
  "      const searchString = injectedParams ? injectedParams.content : window.location.search.substring(1);",
  "      const urlParams = new URLSearchParams(searchString);",
  "",
].join('\n');
const sharedMessageLink = [
  "      /**",
  "       * Build a shareable URL for a specific message.",
  "       * URL format: base?gistId&leafId=<leafId>&targetId=<entryId>",
  "       */",
  "      function buildShareUrl(entryId) {",
  "        // Check for injected base URL (used when loaded in iframe via srcdoc)",
  "        const baseUrlMeta = document.querySelector('meta[name=\"pi-share-base-url\"]');",
  "        const baseUrl = baseUrlMeta ? baseUrlMeta.content : window.location.href.split('?')[0];",
  "",
  "        const url = new URL(window.location.href);",
  "        // Find the gist ID (first query param without value, e.g., ?abc123)",
  "        const gistId = Array.from(url.searchParams.keys()).find(k => !url.searchParams.get(k));",
  "",
  "        // Build the share URL",
  "        const params = new URLSearchParams();",
  "        params.set('leafId', currentLeafId);",
  "        params.set('targetId', entryId);",
  "",
  "        // If we have an injected base URL (iframe context), use it directly",
  "        if (baseUrlMeta) {",
  "          return `${baseUrl}&${params.toString()}`;",
  "        }",
  "",
  "        // Otherwise build from current location (direct file access)",
  "        url.search = gistId ? `?${gistId}&${params.toString()}` : `?${params.toString()}`;",
  "        return url.toString();",
  "      }",
  "",
  "",
].join('\n');
const localMessageLink = [
  "      function buildLocalMessageUrl(entryId) {",
  "        const url = new URL(window.location.href);",
  "        url.search = new URLSearchParams({ leafId: currentLeafId, targetId: entryId }).toString();",
  "        return url.toString();",
  "      }",
  "",
  "",
].join('\n');

const liveSystemFile = /^json-(?:(?:openai-completions|openai-responses|anthropic-messages|openai-codex-responses)-(?:hello|tool-bash)|session-openai-completions-hello)\.stdout$/;
const storedSystemFile = /^(?:json|print)-session-openai-completions-hello\.out\/home\/session\.jsonl$/;

export function deriveApprovedDifference(file, source, active) {
  if (liveSystemFile.test(file)) return addEnvironmentAndPlatformNote(source, 3, file);
  if (storedSystemFile.test(file)) return addEnvironmentAndPlatformNote(source, 1, file);
  if (file === 'edge-version.stdout') {
    const recordedVersion = '1.8.0\n';
    if (source !== recordedVersion) {
      throw new Error(`${file}: ADR-075 expected ${JSON.stringify(recordedVersion)}`);
    }
    return `${appVersion()}\n`;
  }
  if (file === 'edge-auth-login-unknown.stderr') {
    const expected = 'Unknown provider "zzz".\n' + `Providers: ${originalLoginProviders.join(', ')}\n`;
    if (source !== expected) throw new Error(`${file}: ADR-073 expected the original provider list in recorded order`);
    return replaceOnce(source, ', radius, ', ', ', file);
  }
  if (file === 'edge-help.stdout') {
    const help = replaceOnce(replaceOnce(source, shareHelp, '', file), radiusToolExample, '', file);
    const exe = productName('app.executable');
    return replaceOnce(help,
      `  # Add codemode to the default tools\n  ${exe} --tools +codemode\n`,
      `  # Restore the four direct tools\n  ${exe} --tools read,bash,edit,write\n`,
      file, 'ADR-082',
    );
  }
  if (file !== localHtmlFile) return source;

  let derived = replaceOnce(
    source, injectedQuery, '      const urlParams = new URLSearchParams(window.location.search);\n', file,
  );
  derived = replaceOnce(derived, sharedMessageLink, localMessageLink, file);
  derived = replaceOnce(
    derived,
    '            const shareUrl = buildShareUrl(entryId);\n            copyToClipboard(shareUrl, btn);\n',
    '            copyToClipboard(buildLocalMessageUrl(entryId), btn);\n',
    file,
  );
  derived = replaceOnce(
    derived,
    'html += formatExpandableOutput(output, 10, lang);',
    "html += formatExpandableOutput(output.replace(/(^|\\n)\\d+\\|/g, '$1'), 10, lang);",
    file,
  );
  if (!active.has(sidebarWidth)) return derived;

  return replaceOnce(
    derived,
    `      const SIDEBAR_WIDTH_STORAGE_KEY = '${originalName(sidebarWidth)}';\n`,
    `      const SIDEBAR_WIDTH_STORAGE_KEY = '${productName(sidebarWidth)}';\n`,
    file,
  );
}

const recordedCwd = '"cwd":"<cwd>\\n[CWD]\\n</cwd>"}';
const shellDescriptionEnd = 'Optionally provide a timeout in seconds."';

export function addEnvironmentAndPlatformNote(source, count, file) {
  const cwds = source.split(recordedCwd).length - 1;
  const shells = source.split(shellDescriptionEnd).length - 1;
  if (cwds !== count) throw new Error(`${file}: ADR-096 expected ${count} recorded cwd sections, found ${cwds}`);
  if (shells !== count) throw new Error(`${file}: ADR-097 expected ${count} recorded bash descriptions, found ${shells}`);
  return source
    .split(recordedCwd).join('"cwd":"<cwd>\\n[CWD]\\n</cwd>","environment":"<environment>\\nDate: [..]\\n</environment>"}')
    .split(shellDescriptionEnd).join('Optionally provide a timeout in seconds.\\nRuns on [..]"');
}
