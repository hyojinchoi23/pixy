import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import { reverseRpcRecord } from "./product-record.mjs";

const driver = fileURLToPath(new URL("driver.mjs", import.meta.url));
const preamble = (name) => `You are a coding assistant running inside ${name}, a coding agent harness. Help users inspect files, run commands, and modify code.`;
const system = (name) => ({ role: "system", content: "", sections: { preamble: preamble(name), addendum: preamble("Pixy") } });
const user = { ...system("Pixy"), role: "user", content: "echo pixy-rpc-tool-ok" };
const events = (name) => [
	{ type: "message_start", message: system(name) },
	{ type: "message_end", message: system(name) },
	{ type: "agent_end", messages: [system(name), user] },
	{ type: "response", command: "get_messages", success: true, data: { messages: [system(name), user] } },
	{ type: "response", command: "get_fork_messages", success: true, data: { messages: [system("Pixy")] } },
	{ type: "message_end", message: user },
];
const lines = (name) => [
	{ type: "message", message: system(name) },
	{ type: "message", message: user },
	{ type: "custom", message: system("Pixy") },
];
const serialize = (records) => records.map((record) => JSON.stringify(record) + "\n").join("");
const exitRecord = { k: "exit", code: 0, signal: null };
const expected = (name) => serialize([
	...events(name).map((value) => ({ k: "out", value })),
	exitRecord,
	{ k: "file", name: "1.jsonl", lines: lines(name) },
]);

function fakeDriver(t) {
	const sandbox = mkdtempSync(fileURLToPath(new URL(".rpc-test-", import.meta.url)));
	t.after(() => rmSync(sandbox, { recursive: true, force: true }));
	const scenarioPath = join(sandbox, "scenario.json");
	const output = join(sandbox, "out.jsonl");
	const fake = join(sandbox, "fake.mjs");
	return ({ pixy = true, scenario = {}, stdout = events("Pixy"), sessions = lines("Pixy"), exitCode = 0 } = {}) => {
		writeFileSync(scenarioPath, JSON.stringify({ name: "rpc-prompt-tool", llmScenario: "test", steps: [{ closeStdin: true }], ...scenario }));
		writeFileSync(fake, [
			'import { mkdirSync, writeFileSync } from "node:fs";',
			'import { join } from "node:path";',
			'const sessions = join(process.env.PIXY_CODING_AGENT_DIR, "sessions");',
			'mkdirSync(sessions);',
			`writeFileSync(join(sessions, "fake.jsonl"), ${JSON.stringify(serialize(sessions))});`,
			`process.stdout.write(${JSON.stringify(serialize(stdout))});`,
			`process.exitCode = ${exitCode};`,
		].join("\n"));
		const args = [driver, ...(pixy ? ["--pixy"] : []), "--scenario", scenarioPath, "--out", output, "--", process.execPath, fake];
		rmSync(output, { force: true });
		const result = spawnSync(process.execPath, args, { encoding: "utf8", env: { ...process.env, TMPDIR: sandbox }, timeout: 10000 });
		assert.ifError(result.error);
		return { ...result, jsonl: existsSync(output) ? readFileSync(output, "utf8") : undefined };
	};
}

test("RPC driver reverses only default system sections in recorded events and sessions", (t) => {
	const run = fakeDriver(t);
	const original = run({ pixy: false });
	assert.equal(original.status, 0, original.stderr);
	assert.equal(original.jsonl, expected("Pixy"));
	const actual = run();
	assert.equal(actual.status, 0, actual.stderr);
	assert.equal(actual.jsonl, expected("pi"));
});

test("RPC driver preserves caller system prompts and cases without a conversion rule", (t) => {
	const run = fakeDriver(t);
	for (const scenario of [
		{ args: ["--system-prompt", preamble("Pixy")] },
		{ files: { "home/.pixy/agent/SYSTEM.md": preamble("Pixy") } },
		{ name: "rpc-other" },
	]) {
		const actual = run({ scenario });
		assert.equal(actual.status, 0, actual.stderr);
		assert.equal(actual.jsonl, expected("Pixy"));
	}
});

test("RPC driver fails when a generated event or session contains the original preamble", (t) => {
	const run = fakeDriver(t);
	for (const input of [{ stdout: events("pi") }, { sessions: lines("pi") }]) {
		const actual = run(input);
		assert.equal(actual.status, 1, actual.stderr);
		assert.match(actual.stderr, /expected Pixy default line for prompt\.harness/);
		assert.equal(actual.jsonl, undefined);
	}
});

test("RPC JSONL retains event order, section key order, tool text, and exit errors", (t) => {
	const run = fakeDriver(t);
	const stdout = events("Pixy");
	[stdout[0], stdout[1]] = [stdout[1], stdout[0]];
	assert.notEqual(run({ stdout }).jsonl, expected("pi"));
	const sessions = lines("Pixy");
	const { preamble, addendum } = sessions[0].message.sections;
	sessions[0].message.sections = { addendum, preamble };
	assert.notEqual(run({ sessions }).jsonl, expected("pi"));
	sessions[0].message.sections = { preamble, addendum };
	sessions[1].message = { ...user, content: "echo pi-rpc-tool-ok" };
	assert.notEqual(run({ sessions }).jsonl, expected("pi"));
	const failed = run({ exitCode: 7 });
	assert.equal(failed.status, 1);
	assert.match(failed.jsonl, /"k":"exit","code":7,"signal":null,"error":"shutdown: RPC process exited with 7"/);
});

test("RPC product conversion rejects generated original prompts in baseline JSONL", () => {
	const cases = new URL("../../../tests/pi-parity/rpc-cases/", import.meta.url);
	for (const file of readdirSync(cases)) {
		if (!file.endsWith(".jsonl")) continue;
		const jsonl = readFileSync(new URL(file, cases), "utf8");
		const records = jsonl.trimEnd().split("\n").map(JSON.parse);
		assert.throws(() => records.map(reverseRpcRecord), /expected Pixy default line for prompt\.harness/, file);
	}
});

test("Pixy RPC comparison removes only the generated environment section from system messages", (t) => {
	const run = fakeDriver(t);
	const environment = "<environment>\nDate: 2026-12-08 (UTC+09:00)\n</environment>";
	const withEnvironment = (message) => ({
		...message, sections: { ...message.sections, environment },
	});
	const stdout = events("Pixy");
	stdout[0].message = withEnvironment(stdout[0].message);
	stdout[2].messages[0] = withEnvironment(stdout[2].messages[0]);
	stdout[2].messages[1] = withEnvironment(user);
	const sessions = lines("Pixy");
	sessions[0].message = withEnvironment(sessions[0].message);
	const original = run({ pixy: false, stdout, sessions });
	assert.equal(original.jsonl, serialize([
		...stdout.map((value) => ({ k: "out", value })),
		exitRecord,
		{ k: "file", name: "1.jsonl", lines: sessions },
	]));
	const actual = run({ stdout, sessions });
	assert.equal(actual.status, 0, actual.stderr);
	const compared = expected("pi").trimEnd().split("\n").map(JSON.parse);
	compared[2].value.messages[1] = withEnvironment(user);
	assert.equal(actual.jsonl, serialize(compared));
});
