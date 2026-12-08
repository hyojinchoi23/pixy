import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import { originalName, productName } from "../identity/names.mjs";
import { compareRun as compareAgent } from "./agent-loop/compare.mjs";
import { compareRun as compareAi } from "./ai-stream/compare.mjs";
import { compareRun as comparePrompt } from "./system-prompt/compare.mjs";

for (const suite of ["agent-loop", "ai-stream", "system-prompt"]) {
	test(`${suite} fails when the prefix matches nothing`, () => {
		const script = fileURLToPath(new URL(`./${suite}/compare.mjs`, import.meta.url));
		const run = spawnSync(process.execPath, [script, "no-matching-scenario-"], { encoding: "utf8" });
		assert.ifError(run.error);
		assert.match(run.stdout, /^0\/0 /);
		assert.equal(run.status, 1, run.stderr);
	});
}

const codex = { api: "openai-codex-responses" };
const aiRun = (originator) => ({
	requests: [{ method: "POST", url: "https://example.invalid", headers: { originator, "x-custom": "pixy" },
		body: { originator: "pixy", messages: ["first", "second"] } }],
	events: [], result: null, error: null,
});

test("ai-stream reverses only the default Codex originator", () => {
	const id = "provider.defaultOriginator";
	const expected = aiRun(originalName(id));
	assert.deepEqual(compareAi(expected, aiRun(productName(id)), codex), []);
	assert.match(compareAi(expected, aiRun(originalName(id)), codex)[0], /headers\.originator/);
	assert.match(compareAi(expected, aiRun("pixy-extra"), codex)[0], /headers\.originator/);
	assert.match(compareAi(expected, aiRun("pixy"), { api: "openai-responses" })[0], /headers\.originator/);
	const actual = aiRun("pixy");
	actual.requests[0].body.messages.reverse();
	assert.match(compareAi(expected, actual, codex)[0], /body\.messages\[0\]/);
	actual.requests[0].body.messages.reverse();
	actual.requests[0].headers["x-custom"] = "pi";
	assert.match(compareAi(expected, actual, codex)[0], /headers\.x-custom/);
});

test("ai-stream preserves explicit originator headers from the model and the caller", () => {
	for (const source of ["model", "options"]) {
		const scenario = { ...codex, [source]: { headers: { Originator: "pixy" } } };
		assert.deepEqual(compareAi(aiRun("pixy"), aiRun("pixy"), scenario), []);
		assert.match(compareAi(aiRun("pixy"), aiRun("pi"), scenario)[0], /headers\.originator/);
		scenario[source].headers.Originator = null;
		const expected = aiRun("pixy");
		delete expected.requests[0].headers.originator;
		assert.match(compareAi(expected, aiRun("pixy"), scenario)[0], /headers\.originator/);
	}
});

const pixyAttribution = {
	name: productName("provider.attributionName"),
	url: productName("provider.attributionUrl"),
	categories: [productName("provider.attributionCategory")],
};
const piAttribution = {
	name: originalName("provider.attributionName"),
	url: originalName("provider.attributionUrl"),
	categories: [originalName("provider.attributionCategory")],
};
const agentRun = (attribution) => ({
	trace: [
		{ kind: "stream", options: { identity: { attribution } }, context: { messages: ["pixy", "pi"] } },
		{ kind: "event", options: { identity: { attribution: pixyAttribution } } },
	],
	messages: [], error: null,
});

test("agent-loop reverses default stream attribution and still compares other values and array order", () => {
	const expected = agentRun(piAttribution);
	assert.equal(compareAgent(expected, agentRun(pixyAttribution), {}), undefined);
	assert.match(compareAgent(expected, agentRun(piAttribution), {}), /attribution\.name/);
	assert.match(compareAgent(expected, agentRun({ ...pixyAttribution, url: piAttribution.url }), {}), /attribution\.url/);
	assert.match(compareAgent(expected, agentRun({ ...pixyAttribution, categories: ["custom"] }), {}), /attribution\.categories/);
	const actual = agentRun(pixyAttribution);
	actual.trace[0].context.messages.reverse();
	assert.match(compareAgent(expected, actual, {}), /context\.messages\[0\]/);
});

test("agent-loop preserves caller attribution including explicit null", () => {
	for (const attribution of [pixyAttribution, null]) {
		const scenario = { config: { identity: { attribution } } };
		assert.equal(compareAgent(agentRun(attribution), agentRun(attribution), scenario), undefined);
		assert.match(compareAgent(agentRun(attribution), agentRun(piAttribution), scenario), /attribution/);
	}
});

const prompt = (harness, env, docsTitle, docsReading) => [
	`You are a coding assistant running ${harness}, a coding agent harness. Help users inspect files, run commands, and modify code.`,
	"<tools>\n- pixy: User tool\n</tools>",
	`<rules>\n- You can inspect ${env} environment variables for current model and session details.\n</rules>`,
	`<docs>\n${docsTitle} (read only when the user asks about the harness itself, its SDK, extensions, themes, skills, or TUI):\n- Main documentation: README.md\n- Additional docs: docs\n- Examples: examples (extensions, custom tools, SDK)\n- When ${docsReading} or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory\n</docs>`,
].join("\n\n");
const piPrompt = prompt("inside pi", "PI_*", "Pi documentation", "reading pi docs");
const pixyPrompt = prompt("inside Pixy", "PIXY_*", "Bundled upstream documentation", "reading the bundled upstream docs");
const addendum = `\n\n<addendum>\n${pixyPrompt}\n</addendum>`;

test("system-prompt reverses only the generated preamble, docs, and environment guideline", (t) => {
	const sandbox = mkdtempSync(fileURLToPath(new URL(".prompt-test-", import.meta.url)));
	t.after(() => rmSync(sandbox, { recursive: true, force: true }));
	const expected = { systemPrompt: piPrompt + addendum, tools: [{ name: "pixy", label: "Pixy" }] };
	const actual = { ...expected, systemPrompt: pixyPrompt + addendum };
	assert.deepEqual(comparePrompt(expected, actual, { sandbox }), []);
	for (const id of ["prompt.harness", "prompt.sessionEnvironment", "prompt.documentationTitle", "prompt.documentationReading"]) {
		const stale = { ...actual, systemPrompt: pixyPrompt.replace(productName(id), originalName(id)) + addendum };
		assert.throws(() => comparePrompt(expected, stale, { sandbox }), { message: `expected Pixy default line for ${id}` });
	}
	assert.match(comparePrompt(expected, { ...actual, systemPrompt: pixyPrompt + addendum + "!" }, { sandbox })[0], /systemPrompt/);
	assert.match(comparePrompt(expected, { ...actual, systemPrompt: prompt("inside Pixy", "PIXY_*", "Bundled upstream documentation", "reading the project docs") + addendum }, { sandbox })[0], /systemPrompt/);
	assert.match(comparePrompt(expected, { ...actual, tools: [{ label: "Pixy", name: "pixy" }] }, { sandbox })[0], /key order/);
	assert.match(comparePrompt(expected, { ...actual, tools: [{ name: "pi", label: "Pixy" }] }, { sandbox })[0], /tools\[0\]\.name/);

	for (const dir of [join(sandbox, "home", ".pixy", "agent"), join(sandbox, ".pixy")]) {
		mkdirSync(dir, { recursive: true });
		const path = join(dir, "SYSTEM.md");
		writeFileSync(path, pixyPrompt);
		assert.deepEqual(comparePrompt(actual, actual, { sandbox }), []);
		assert.match(comparePrompt(actual, expected, { sandbox })[0], /systemPrompt/);
		rmSync(path);
	}
});

test("system-prompt comparison excludes Pixy's date section after cwd", (t) => {
	const sandbox = mkdtempSync(fileURLToPath(new URL(".prompt-test-", import.meta.url)));
	t.after(() => rmSync(sandbox, { recursive: true, force: true }));
	const cwd = "\n\n<cwd>\n/work\n</cwd>";
	const environment = "\n\n<environment>\nDate: 2026-12-08 (UTC+09:00)\n</environment>";
	const section = "\n\n<custom>\nKeep this\n</custom>";
	const expected = { systemPrompt: piPrompt + cwd + section };
	const actual = { systemPrompt: pixyPrompt + cwd + environment + section };
	assert.deepEqual(comparePrompt(expected, actual, { sandbox }), []);
	assert.match(comparePrompt(expected, { systemPrompt: pixyPrompt + cwd + environment }, { sandbox })[0], /systemPrompt/);
});
