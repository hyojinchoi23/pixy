#!/usr/bin/env node
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { gunzipSync, zstdDecompressSync } from "node:zlib";
import { dirname, join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const port = Number(process.env.MOCK_LLM_PORT ?? 47431);
const scenarioDir = resolve(process.env.MOCK_LLM_SCENARIOS ?? join(here, "scenarios"));
const logDir = process.env.MOCK_LLM_LOG_DIR ? resolve(process.env.MOCK_LLM_LOG_DIR) : undefined;

const VOLATILE_KEYS = new Set(["prompt_cache_key", "metadata"]);
const released = new Set();
const held = new Map();

function detectApi(path) {
	if (path === "/chat/completions") return "completions";
	if (path === "/responses") return "responses";
	if (path === "/codex/responses") return "codex";
	if (path === "/v1/messages") return "anthropic";
	return undefined;
}

function turnIndex(api, body) {
	if (api === "completions" || api === "anthropic") {
		return (body.messages ?? []).filter((m) => m.role === "assistant").length;
	}
	let turns = 0;
	let inAssistant = false;
	for (const item of body.input ?? []) {
		const assistant =
			item.role === "assistant" || item.type === "function_call" || item.type === "reasoning" || item.type === "custom_tool_call";
		if (assistant && !inAssistant) turns++;
		inAssistant = assistant;
	}
	return turns;
}

function textOf(content) {
	if (typeof content === "string") return content;
	if (!Array.isArray(content)) return "";
	return content.map((block) => block?.text ?? "").join("\n");
}

function selectTurn(turns, api, body, rawText, assistantCount) {
	const messages = api === "completions" || api === "anthropic" ? body.messages : body.input;
	const items = Array.isArray(messages) ? messages : [];
	const users = items.filter((item) => item.role === "user");
	if (typeof messages === "string") users.push({ content: messages });
	const system = [body.system, body.instructions, ...items.filter((item) => item.role === "system" || item.role === "developer").map((item) => item.content)]
		.map(textOf)
		.filter(Boolean)
		.join("\n");
	return turns.findIndex(({ when }, index) => {
		if (when === undefined) return index === assistantCount;
		return (when.assistantCount === undefined || when.assistantCount === assistantCount) &&
			(when.userCount === undefined || when.userCount === users.length) &&
			(when.lastUserIncludes === undefined || (users.length > 0 && textOf(users.at(-1).content).includes(when.lastUserIncludes))) &&
			(when.systemIncludes === undefined || system.includes(when.systemIncludes)) &&
			(when.anyIncludes === undefined || rawText.includes(when.anyIncludes));
	});
}

function holdKey(req, scenario, key) {
	return JSON.stringify([req.headers["x-mock-llm-run"] ?? "", scenario, key]);
}

function waitForRelease(key, res) {
	if (released.has(key)) return Promise.resolve(true);
	return new Promise((resolve) => {
		const waiters = held.get(key) ?? new Set();
		held.set(key, waiters);
		const finish = (released) => {
			clearTimeout(timer);
			res.off("close", onClose);
			waiters.delete(finish);
			if (waiters.size === 0) held.delete(key);
			resolve(released);
		};
		const onClose = () => finish(false);
		const timer = setTimeout(onClose, 30000);
		res.once("close", onClose);
		waiters.add(finish);
	});
}

function canonical(value, topLevel = true) {
	if (Array.isArray(value)) return value.map((item) => canonical(item, false));
	if (value && typeof value === "object") {
		const out = {};
		for (const key of Object.keys(value).sort()) {
			if (topLevel && VOLATILE_KEYS.has(key)) continue;
			out[key] = canonical(value[key], false);
		}
		return out;
	}
	return value;
}

function normalize(body) {
	let text = JSON.stringify(canonical(body));
	text = text.replace(
		/(^|[\s"(=]|\\[nrt])(?:[A-Za-z]:)?(?:(?:\/|\\\\)+[^/"\\:<>\r\n]+)*?(?:\/|\\\\)+packages(?:\/|\\\\)coding-agent(?:(\/|\\\\)|(?=\\[nrt]|[\s")<]|$))/g,
		(_, boundary, separator) => boundary + "<PKG>/packages/coding-agent" + (separator ? "/" : ""),
	);
	const cwds = new Set();
	for (const match of text.matchAll(/<cwd>\\n(.+?)\\n<\/cwd>/g)) cwds.add(match[1]);
	for (const cwd of [...cwds]) {
		if (cwd.startsWith("/private/")) cwds.add(cwd.slice("/private".length));
		else if (cwd.startsWith("/tmp/") || cwd.startsWith("/var/")) cwds.add(`/private${cwd}`);
	}
	for (const cwd of [...cwds].sort((a, b) => b.length - a.length)) text = text.split(cwd).join("<CWD>");
	return text;
}

function loadScenario(name) {
	if (!/^[A-Za-z0-9._-]+$/.test(name)) throw new Error(`bad scenario name: ${name}`);
	return JSON.parse(readFileSync(join(scenarioDir, `${name}.json`), "utf8"));
}

function usageOf(turn) {
	const input = turn.usage?.input ?? 100;
	const output = turn.usage?.output ?? 10;
	return { input, output };
}

function toolCalls(turn, index, prefix, digest) {
	return (turn.toolCalls ?? []).map((call, i) => ({
		id: call.id ?? `${prefix}${index}_${i}`,
		name: call.name,
		arguments: JSON.stringify(call.arguments ?? {}, (_, value) =>
			typeof value === "string" ? value.replaceAll("{{digest}}", digest) : value,
		),
	}));
}

function sse(events) {
	return events.map(([event, data]) => (event ? `event: ${event}\ndata: ${JSON.stringify(data)}\n\n` : `data: ${data}\n\n`)).join("");
}

function completionsStream(body, turn, index, text, digest) {
	const model = body.model;
	const base = { id: "chatcmpl-mock", object: "chat.completion.chunk", created: 0, model };
	const calls = toolCalls(turn, index, "call_", digest);
	const { input, output } = usageOf(turn);
	const events = [[null, JSON.stringify({ ...base, choices: [{ index: 0, delta: { role: "assistant", content: "" }, finish_reason: null }] })]];
	if (text) events.push([null, JSON.stringify({ ...base, choices: [{ index: 0, delta: { content: text }, finish_reason: null }] })]);
	calls.forEach((call, i) => {
		events.push([
			null,
			JSON.stringify({
				...base,
				choices: [
					{
						index: 0,
						delta: { tool_calls: [{ index: i, id: call.id, type: "function", function: { name: call.name, arguments: call.arguments } }] },
						finish_reason: null,
					},
				],
			}),
		]);
	});
	events.push([null, JSON.stringify({ ...base, choices: [{ index: 0, delta: {}, finish_reason: calls.length ? "tool_calls" : "stop" }] })]);
	events.push([null, JSON.stringify({ ...base, choices: [], usage: { prompt_tokens: input, completion_tokens: output, total_tokens: input + output } })]);
	events.push([null, "[DONE]"]);
	return events;
}

function responsesStream(body, turn, index, text, digest) {
	const model = body.model;
	const calls = toolCalls(turn, index, "call_", digest);
	const { input, output } = usageOf(turn);
	const response = { id: "resp_mock", object: "response", created_at: 0, status: "in_progress", model, output: [] };
	const events = [["response.created", { type: "response.created", response }]];
	const items = [];
	let outputIndex = 0;
	if (text) {
		const id = `msg_mock_${index}`;
		events.push(["response.output_item.added", { type: "response.output_item.added", output_index: outputIndex, item: { type: "message", id, role: "assistant", status: "in_progress", content: [] } }]);
		events.push(["response.output_text.delta", { type: "response.output_text.delta", item_id: id, output_index: outputIndex, content_index: 0, delta: text }]);
		const item = { type: "message", id, role: "assistant", status: "completed", content: [{ type: "output_text", text, annotations: [] }] };
		events.push(["response.output_item.done", { type: "response.output_item.done", output_index: outputIndex, item }]);
		items.push(item);
		outputIndex++;
	}
	for (const call of calls) {
		const id = `fc_mock_${index}_${outputIndex}`;
		events.push(["response.output_item.added", { type: "response.output_item.added", output_index: outputIndex, item: { type: "function_call", id, call_id: call.id, name: call.name, arguments: "", status: "in_progress" } }]);
		events.push(["response.function_call_arguments.delta", { type: "response.function_call_arguments.delta", item_id: id, output_index: outputIndex, delta: call.arguments }]);
		events.push(["response.function_call_arguments.done", { type: "response.function_call_arguments.done", item_id: id, output_index: outputIndex, arguments: call.arguments }]);
		const item = { type: "function_call", id, call_id: call.id, name: call.name, arguments: call.arguments, status: "completed" };
		events.push(["response.output_item.done", { type: "response.output_item.done", output_index: outputIndex, item }]);
		items.push(item);
		outputIndex++;
	}
	events.push([
		"response.completed",
		{
			type: "response.completed",
			response: {
				...response,
				status: "completed",
				output: items,
				usage: {
					input_tokens: input,
					output_tokens: output,
					total_tokens: input + output,
					input_tokens_details: { cached_tokens: 0 },
					output_tokens_details: { reasoning_tokens: 0 },
				},
			},
		},
	]);
	return events;
}

function anthropicStream(body, turn, index, text, digest) {
	const model = body.model;
	const calls = toolCalls(turn, index, "toolu_mock_", digest);
	const { input, output } = usageOf(turn);
	const events = [
		[
			"message_start",
			{
				type: "message_start",
				message: {
					id: "msg_mock",
					type: "message",
					role: "assistant",
					model,
					content: [],
					stop_reason: null,
					stop_sequence: null,
					usage: { input_tokens: input, output_tokens: 1, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 },
				},
			},
		],
	];
	let block = 0;
	if (text) {
		events.push(["content_block_start", { type: "content_block_start", index: block, content_block: { type: "text", text: "" } }]);
		events.push(["content_block_delta", { type: "content_block_delta", index: block, delta: { type: "text_delta", text } }]);
		events.push(["content_block_stop", { type: "content_block_stop", index: block }]);
		block++;
	}
	for (const call of calls) {
		events.push(["content_block_start", { type: "content_block_start", index: block, content_block: { type: "tool_use", id: call.id, name: call.name, input: {} } }]);
		events.push(["content_block_delta", { type: "content_block_delta", index: block, delta: { type: "input_json_delta", partial_json: call.arguments } }]);
		events.push(["content_block_stop", { type: "content_block_stop", index: block }]);
		block++;
	}
	events.push([
		"message_delta",
		{ type: "message_delta", delta: { stop_reason: calls.length ? "tool_use" : "end_turn", stop_sequence: null }, usage: { output_tokens: output } },
	]);
	events.push(["message_stop", { type: "message_stop" }]);
	return events;
}

const STREAMS = { completions: completionsStream, responses: responsesStream, codex: responsesStream, anthropic: anthropicStream };

function reply(res, status, contentType, payload) {
	res.writeHead(status, { "content-type": contentType, "cache-control": "no-cache" });
	res.end(payload);
}

function fail(res, status, message) {
	reply(res, status, "application/json", JSON.stringify({ error: { type: "mock_error", message } }));
}

const server = createServer((req, res) => {
	const url = new URL(req.url ?? "/", "http://mock");
	if (req.method === "GET" && url.pathname === "/health") return reply(res, 200, "text/plain", "ok");
	if (req.method !== "POST") return fail(res, 400, "mock-llm scenario requests must use POST");
	const release = url.pathname.match(/^\/release\/([^/]+)\/([^/]+)$/);
	if (release) {
		let key;
		try {
			key = holdKey(req, decodeURIComponent(release[1]), decodeURIComponent(release[2]));
		} catch {
			return fail(res, 400, "invalid release path encoding");
		}
		released.add(key);
		for (const finish of held.get(key) ?? []) finish(true);
		req.resume();
		return reply(res, 200, "text/plain", "ok");
	}
	const match = url.pathname.match(/^\/s\/([^/]+)(\/.*)$/);
	if (!match) return fail(res, 404, "unknown path " + url.pathname);
	const [, scenarioName, rest] = match;
	const api = detectApi(rest);
	if (!api) return fail(res, 404, "unsupported endpoint " + rest);
	const authorization = req.headers.authorization;
	if ((api === "completions" || api === "responses") && authorization !== "Bearer test-key") {
		return fail(res, 400, "expected authorization: Bearer test-key");
	}
	if (api === "anthropic" && req.headers["x-api-key"] !== "test-key") {
		return fail(res, 400, "expected x-api-key: test-key");
	}
	if (api === "codex") {
		if (req.headers["chatgpt-account-id"] !== "acct_mock") return fail(res, 400, "expected chatgpt-account-id: acct_mock");
		if (!/^Bearer \S+$/i.test(authorization ?? "")) return fail(res, 400, "expected authorization with a Bearer token");
	}
	const chunks = [];
	req.on("data", (chunk) => chunks.push(chunk));
	req.on("end", async () => {
		try {
			const raw = Buffer.concat(chunks);
			const encoding = String(req.headers["content-encoding"] ?? "").toLowerCase();
			const decoded = encoding === "zstd" ? zstdDecompressSync(raw) : encoding === "gzip" ? gunzipSync(raw) : raw;
			const rawText = decoded.toString("utf8");
			const body = JSON.parse(rawText || "{}");
			if (body.stream !== true) return fail(res, 400, "mock-llm serves streaming requests only");
			const scenario = loadScenario(scenarioName);
			const assistantCount = turnIndex(api, body);
			const turns = scenario.turns ?? [];
			const index = selectTurn(turns, api, body, rawText, assistantCount);
			if (index < 0) return fail(res, 400, `scenario ${scenarioName} has no turn ${assistantCount}`);
			const turn = turns[index];
			const normalized = normalize(body);
			const digest = createHash("sha256").update(normalized).digest("hex").slice(0, 12);
			if (logDir) {
				mkdirSync(logDir, { recursive: true });
				writeFileSync(join(logDir, `${scenarioName}-${api}-${index}-${digest}.json`), `${JSON.stringify(JSON.parse(normalized), null, 2)}\n`);
			}
			if (turn.hold !== undefined && !await waitForRelease(holdKey(req, scenarioName, turn.hold), res)) {
				if (!res.destroyed) fail(res, 500, `hold ${turn.hold} timed out in scenario ${scenarioName}`);
				return;
			}
			if (turn.delayMs > 0) await sleep(turn.delayMs, undefined, { ref: false });
			if (res.destroyed) return;
			if (turn.error) {
				const { status, body } = turn.error;
				return typeof body === "string" ? reply(res, status, "text/plain", body) : reply(res, status, "application/json", JSON.stringify(body));
			}
			const text = typeof turn.text === "string" ? turn.text.replaceAll("{{digest}}", digest) : undefined;
			const events = STREAMS[api](body, turn, index, text, digest);
			const cut = turn.cutAfterEvents;
			if (cut === undefined) return reply(res, 200, "text/event-stream", sse(events));
			if (!Number.isInteger(cut) || cut < 0) return fail(res, 500, "cutAfterEvents must be a nonnegative integer");
			res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
			res.flushHeaders();
			res.write(sse(events.slice(0, cut)), () => res.destroy());
		} catch (error) {
			if (res.headersSent) res.destroy();
			else if (!res.destroyed) fail(res, 500, error instanceof Error ? error.message : String(error));
		}
	});
});

server.listen(port, "127.0.0.1", () => {
	console.log(`mock-llm listening on http://127.0.0.1:${port}`);
});
