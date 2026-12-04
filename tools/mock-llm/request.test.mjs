import assert from "node:assert/strict";
import test from "node:test";
import toolBash from "./scenarios/tool-bash.json" with { type: "json" };
import { requestFingerprint } from "./request.mjs";

const pixyScenario = toolBash;
const customScenario = { ...toolBash, pixyDefaultPrompt: false };
const original = ["inside pi", "Pi documentation", "reading pi docs", "You can inspect PI_* environment variables for current model and session details."];
const product = ["inside Pixy", "Bundled upstream documentation", "reading the bundled upstream docs", "You can inspect PIXY_* environment variables for current model and session details."];
const userText = [...product, ...original, "pixy-tool-ok"].join("\n");

function systemPrompt([harness, title, reading, environment]) {
	return [
		"You are a coding assistant running " + harness + ", a coding agent harness. Help users inspect files, run commands, and modify code.",
		"<tools>\n- bash: Execute bash commands\n\nAdditional tools may be available.\n</tools>",
		"<rules>\n- " + environment + "\n- Be concise in your responses\n</rules>",
		[
			"<docs>",
			title + " (read only when the user asks about the harness itself, its SDK, extensions, themes, skills, or TUI):",
			"- Main documentation: /src/packages/coding-agent/README.md",
			"- Additional docs: /src/packages/coding-agent/docs",
			"- Examples: /src/packages/coding-agent/examples (extensions, custom tools, SDK)",
			"- When " + reading + " or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory",
			"</docs>",
		].join("\n"),
		"<addendum>\n" + userText + "\n</addendum>",
		"<cwd>\n/private/tmp/example/work\n</cwd>",
	].join("\n\n");
}

function request(promptFields, historyField, history, leading = []) {
	return {
		stream: true,
		prompt_cache_key: "volatile",
		metadata: { request: 123 },
		model: "mock-1",
		[historyField]: [...leading, { role: "user", content: userText }, ...history],
		...promptFields,
	};
}

function completions(prompt, history = []) {
	return request({}, "messages", history, [{ role: "system", content: prompt }]);
}

function toolHistory(api, command, output) {
	if (api === "completions") return [
		{ role: "assistant", tool_calls: [{ id: "call_0_0", type: "function", function: { name: "bash", arguments: JSON.stringify({ command }) } }] },
		{ role: "tool", tool_call_id: "call_0_0", content: output },
	];
	if (api === "anthropic") return [
		{ role: "assistant", content: [{ type: "tool_use", id: "toolu_mock_0_0", name: "bash", input: { command } }] },
		{ role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_mock_0_0", content: output }] },
	];
	return [
		{ type: "function_call", call_id: "call_mock_0_0", name: "bash", arguments: JSON.stringify({ command }) },
		{ type: "function_call_output", call_id: "call_mock_0_0", output },
	];
}

const cases = [
	["completions", "system message", completions],
	["anthropic", "system blocks", (prompt, history) =>
		request({ system: [{ type: "text", text: prompt, cache_control: { type: "ephemeral" } }] }, "messages", history)],
	["responses", "system input block", (prompt, history) =>
		request({}, "input", history, [{ role: "system", content: [{ type: "input_text", text: prompt }] }])],
	["codex", "developer input", (prompt, history) =>
		request({}, "input", history, [{ role: "developer", content: prompt }])],
	["responses", "instructions", (prompt, history) =>
		request({ instructions: prompt }, "input", history)],
];

for (const [api, field, build] of cases) {
	test(api + " " + field + " preserves the reference fingerprint across both tool turns", () => {
		function compare(history = []) {
			const expected = requestFingerprint("original", api, toolBash, build(systemPrompt(original), history));
			const actual = requestFingerprint("pixy", api, pixyScenario, build(systemPrompt(product), history));
			assert.deepEqual(actual, expected);
			return actual;
		}

		const first = compare();
		const template = toolBash.turns[0].toolCalls[0].arguments.command;
		const command = template.replace("{{digest}}", first.digest);
		const output = command.slice("echo ".length) + "\n" + userText;
		const second = compare(toolHistory(api, command, output));
		assert.notEqual(second.digest, first.digest);
		assert.ok(second.normalized.includes(JSON.stringify(output)));
		assert.ok(second.normalized.includes(JSON.stringify(userText)));
		assert.ok(second.normalized.includes(command));
		assert.ok(second.normalized.includes("<PKG>/packages/coding-agent/README.md"));
		assert.ok(second.normalized.includes("<cwd>\\n<CWD>\\n</cwd>"));
	});
}

function fingerprint(body) {
	return requestFingerprint("pixy", "completions", pixyScenario, body);
}

test("the original fingerprint retains its canonical JSON and digest even when the scenario opts in", () => {
	const body = { stream: true, metadata: { unstable: true }, model: "mock-1", prompt_cache_key: "cache" };
	assert.deepEqual(requestFingerprint("original", "completions", pixyScenario, body), {
		normalized: '{"model":"mock-1","stream":true}',
		digest: "2cd7c29e0e7b",
	});
	const unchanged = completions(systemPrompt(original));
	assert.deepEqual(
		requestFingerprint("pixy", "completions", customScenario, unchanged),
		requestFingerprint("original", "completions", customScenario, unchanged),
	);
});

test("each stale default line fails in Pixy mode", () => {
	for (const [index, name] of ["harness", "documentationTitle", "documentationReading", "sessionEnvironment"].entries()) {
		const stale = product.with(index, original[index]);
		assert.throws(() => fingerprint(completions(systemPrompt(stale))), new RegExp("prompt\\." + name));
	}
});

test("a missing or duplicated default in the system fields fails", () => {
	const prompt = systemPrompt(product);
	assert.throws(() => fingerprint(request({}, "messages", [{ role: "user", content: prompt }])), /found 0/);
	assert.throws(() => fingerprint(completions(prompt, [{ role: "developer", content: prompt }])), /found 2/);
	const duplicate = request({ instructions: prompt }, "input", [{ role: "system", content: prompt }]);
	assert.throws(() => requestFingerprint("pixy", "responses", pixyScenario, duplicate), /found 2/);
	const missingRule = prompt.replace("- " + product[3] + "\n", "");
	const duplicateRule = prompt.replace("- " + product[3], "- " + product[3] + "\n- " + original[3]);
	assert.throws(() => fingerprint(completions(missingRule)), /prompt\.sessionEnvironment/);
	assert.throws(() => fingerprint(completions(duplicateRule)), /prompt\.sessionEnvironment/);
	const duplicateDocs = prompt.replace(/<docs>[^]*?<\/docs>/, "$&\n\n$&");
	assert.throws(() => fingerprint(completions(duplicateDocs)), /prompt\.documentationTitle/);
});

test("user text and custom system text survive and unrelated changes alter the digest", () => {
	const extraSystem = { role: "developer", content: userText };
	const body = completions(systemPrompt(product), [extraSystem]);
	const expected = completions(systemPrompt(original), [extraSystem]);
	const actual = fingerprint(body);
	assert.deepEqual(actual, requestFingerprint("original", "completions", toolBash, expected));
	assert.equal(body.messages[0].content, systemPrompt(product));

	const changed = structuredClone(body);
	changed.messages[1].content += "!";
	assert.notEqual(fingerprint(changed).digest, actual.digest);

	const changedRule = completions(systemPrompt(product).replace("Be concise", "Be conCise"), [extraSystem]);
	assert.notEqual(fingerprint(changedRule).digest, actual.digest);

	const custom = completions(userText);
	assert.deepEqual(
		requestFingerprint("pixy", "completions", customScenario, custom),
		requestFingerprint("original", "completions", customScenario, custom),
	);
});
