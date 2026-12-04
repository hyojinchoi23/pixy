import assert from 'node:assert/strict';
import test from 'node:test';
import { convertCaseFile } from './rename.mjs';

test('derives the help expectation at the update target only', () => {
  const input = '  pixy update [source|self|pi]   Update pi, extensions, or model catalogs\n';
  const convert = (source) => convertCaseFile('edge-help', 'edge-help.stdout', source, new Set(['cli.updateTargetsUsage']));
  assert.equal(convert(input), '  pixy update [source|self|pixy]   Update pi, extensions, or model catalogs\n');
  assert.throws(() => convert(input + input), /expected one recorded line/);
  assert.throws(() => convert(input.replace('[source|self|pi]', '[source|self|pixy]')), /expected one recorded line/);
  assert.equal(convertCaseFile('edge-help', 'edge-help.stdout', input, new Set()), input);
});

test('rewrites only the environment assignment key in the benchmark input', () => {
  const input = [
    'args = ["--", "PI_STARTUP_BENCHMARK"]',
    'env.add.PIXY_CODING_AGENT_DIR = "home/.pixy/agent"',
    'env.add.PI_STARTUP_BENCHMARK = "PI_STARTUP_BENCHMARK"',
    'env.add.OTHER = "PI_STARTUP_BENCHMARK"',
    'status.code = 1',
    '',
  ].join('\n');
  const ids = new Set(['env.startupBenchmark', 'env.codingAgentDir']);
  const convert = (source) => convertCaseFile('edge-print-benchmark', 'edge-print-benchmark.toml', source, ids);
  assert.equal(convert(input), input.replace('env.add.PI_STARTUP_BENCHMARK', 'env.add.PIXY_STARTUP_BENCHMARK'));
  assert.throws(() => convert(`${input}env.add."PIXY_STARTUP_BENCHMARK" = "1"\n`), /environment key collision/);
  assert.equal(
    convertCaseFile('edge-print-benchmark', 'edge-print-benchmark.stderr', 'Error: PI_STARTUP_BENCHMARK only supports interactive mode\n', ids),
    'Error: PIXY_STARTUP_BENCHMARK only supports interactive mode\n',
  );
});

test('rewrites the update target position and preserves options, commands and prompts', () => {
  const ids = new Set(['cli.updateSelfTarget']);
  const convert = (source) => convertCaseFile('update-target', 'update-target.toml', source, ids);
  assert.equal(convert('args = ["update", "pi", "--", "pi"]\n'), 'args = ["update", "pixy", "--", "pi"]\n');
  for (const line of ['["update", "--", "pi"]', '["update", "--extension", "pi"]', '["-p", "update", "pi"]']) {
    assert.equal(convert(`args = ${line}\n`), `args = ${line}\n`);
  }
  const unrelated = '[other]\nargs = ["update", "pi"]\n';
  assert.equal(convert(unrelated), unrelated);
});

test('rewrites a local extension manifest key without reserializing its values', () => {
  const ids = new Set(['extension.packageManifest']);
  const convert = (source) => convertCaseFile('edge-install-local', 'edge-install-local.in/pkg/package.json', source, ids);
  const input = '{ "pi" : {"pi": "pi"}, "count": 1e+5, "name": "pi" }\n';
  assert.equal(convert(input), '{ "pixy" : {"pi": "pi"}, "count": 1e+5, "name": "pi" }\n');
  assert.throws(() => convert('{"pi":{},"p\\u0069xy":{}}'), /manifest key collision/);
});

test('uses only the recorded system-message locations in JSONL output', () => {
  const ids = new Set(['prompt.harness']);
  const old = 'You are a coding assistant running inside pi, a coding agent harness. Help users inspect files, run commands, and modify code.';
  const updated = 'You are a coding assistant running inside Pixy, a coding agent harness. Help users inspect files, run commands, and modify code.';
  const section = `{"preamble":"${old}"}`;
  const system = `{"role":"system","content":"","sections":${section},"timestam[..]}`;
  const user = `{"role":"user","content":"${old}"}`;
  const command = '{"type":"tool_execution_start","args":{"command":"echo pixy-tool-ok"}}';
  const input = `{"type":"message_start","message":${system}}\n${command}\n{"type":"message_end","message":${system}}\n{"type":"agent_end","messages":[${system},${user}]}\n`;
  const expected = input.replaceAll(system, system.replace(old, updated));
  assert.equal(convertCaseFile('json-openai-completions-tool-bash', 'json-openai-completions-tool-bash.stdout', input, ids), expected);
  const session = `{"type":"message","id":"[..]","parentId":"[..]","timestamp":"[..]","message":${system}}\n`;
  assert.equal(convertCaseFile('print-session-openai-completions-hello', 'print-session-openai-completions-hello.out/home/session.jsonl', session, ids), session.replace(old, updated));
});
