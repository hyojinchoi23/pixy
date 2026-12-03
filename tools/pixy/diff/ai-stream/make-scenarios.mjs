#!/usr/bin/env node
import { mkdirSync, writeFileSync } from "node:fs";
import { crc32 } from "node:zlib";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const out = join(dirname(fileURLToPath(import.meta.url)), "scenarios");
mkdirSync(out, { recursive: true });

const sse = (events) => events.map(([event, data]) => (event ? `event: ${event}\ndata: ${JSON.stringify(data)}\n\n` : `data: ${typeof data === "string" ? data : JSON.stringify(data)}\n\n`)).join("");

const b64 = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
const codexKey = `${b64({ alg: "none" })}.${b64({ "https://api.openai.com/auth": { chatgpt_account_id: "acct_mock" }, exp: 4102444800 })}.sig`;

const model = (api, provider, baseUrl) => ({
	id: "mock-1",
	name: "Mock 1",
	api,
	provider,
	baseUrl,
	reasoning: false,
	input: ["text"],
	cost: { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 1.25 },
	contextWindow: 128000,
	maxTokens: 4096,
});

const tools = [
	{
		name: "bash",
		description: "Run a shell command",
		parameters: { type: "object", properties: { command: { type: "string" } }, required: ["command"] },
	},
];

const context = (withToolResult) => ({
	systemPrompt: "You are a test agent. cwd: /work",
	messages: [
		{ role: "user", content: "run the check", timestamp: 1700000000000 },
		...(withToolResult
			? [
					{
						role: "assistant",
						content: [{ type: "toolCall", id: "call_0_0", name: "bash", arguments: { command: "echo hi" } }],
						api: "openai-completions",
						provider: "mock",
						model: "mock-1",
						usage: { input: 10, output: 5, cacheRead: 0, cacheWrite: 0, totalTokens: 15, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
						stopReason: "toolUse",
						timestamp: 1700000000001,
					},
					{ role: "toolResult", toolCallId: "call_0_0", toolName: "bash", content: [{ type: "text", text: "hi\n" }], isError: false, timestamp: 1700000000002 },
				]
			: []),
	],
	tools,
});

const completionsBody = (text, call) => {
	const base = { id: "chatcmpl-mock", object: "chat.completion.chunk", created: 0, model: "mock-1" };
	const events = [[null, { ...base, choices: [{ index: 0, delta: { role: "assistant", content: "" }, finish_reason: null }] }]];
	if (text) {
		events.push([null, { ...base, choices: [{ index: 0, delta: { content: text.slice(0, 5) }, finish_reason: null }] }]);
		events.push([null, { ...base, choices: [{ index: 0, delta: { content: text.slice(5) }, finish_reason: null }] }]);
	}
	if (call) {
		events.push([null, { ...base, choices: [{ index: 0, delta: { tool_calls: [{ index: 0, id: "call_0_0", type: "function", function: { name: "bash", arguments: '{"comm' } }] }, finish_reason: null }] }]);
		events.push([null, { ...base, choices: [{ index: 0, delta: { tool_calls: [{ index: 0, function: { arguments: 'and":"echo hi"}' } }] }, finish_reason: null }] }]);
	}
	events.push([null, { ...base, choices: [{ index: 0, delta: {}, finish_reason: call ? "tool_calls" : "stop" }] }]);
	events.push([null, { ...base, choices: [], usage: { prompt_tokens: 120, completion_tokens: 8, total_tokens: 128 } }]);
	events.push([null, "[DONE]"]);
	return sse(events);
};

const responsesBody = (text, call, emptyTerminalArguments = false) => {
	const response = { id: "resp_mock", object: "response", created_at: 0, status: "in_progress", model: "mock-1", output: [] };
	const events = [["response.created", { type: "response.created", response }]];
	const items = [];
	if (text) {
		const id = "msg_mock_0";
		events.push(["response.output_item.added", { type: "response.output_item.added", output_index: 0, item: { type: "message", id, role: "assistant", status: "in_progress", content: [] } }]);
		events.push(["response.output_text.delta", { type: "response.output_text.delta", item_id: id, output_index: 0, content_index: 0, delta: text.slice(0, 5) }]);
		events.push(["response.output_text.delta", { type: "response.output_text.delta", item_id: id, output_index: 0, content_index: 0, delta: text.slice(5) }]);
		const item = { type: "message", id, role: "assistant", status: "completed", content: [{ type: "output_text", text, annotations: [] }] };
		events.push(["response.output_item.done", { type: "response.output_item.done", output_index: 0, item }]);
		items.push(item);
	}
	if (call) {
		const id = "fc_mock_0";
		const args = '{"command":"echo hi"}';
		events.push(["response.output_item.added", { type: "response.output_item.added", output_index: items.length, item: { type: "function_call", id, call_id: "call_0_0", name: "bash", arguments: "", status: "in_progress" } }]);
		events.push(["response.function_call_arguments.delta", { type: "response.function_call_arguments.delta", item_id: id, output_index: items.length, delta: args.slice(0, 6) }]);
		events.push(["response.function_call_arguments.delta", { type: "response.function_call_arguments.delta", item_id: id, output_index: items.length, delta: args.slice(6) }]);
		const item = { type: "function_call", id, call_id: "call_0_0", name: "bash", arguments: args, status: "completed" };
		if (!emptyTerminalArguments) {
			events.push(["response.function_call_arguments.done", { type: "response.function_call_arguments.done", item_id: id, output_index: items.length, arguments: args }]);
		}
		const doneItem = emptyTerminalArguments ? { ...item, arguments: "" } : item;
		events.push(["response.output_item.done", { type: "response.output_item.done", output_index: items.length, item: doneItem }]);
		items.push(doneItem);
	}
	events.push(["response.completed", { type: "response.completed", response: { ...response, status: "completed", output: items, usage: { input_tokens: 120, output_tokens: 8, total_tokens: 128, input_tokens_details: { cached_tokens: 0 }, output_tokens_details: { reasoning_tokens: 0 } } } }]);
	return sse(events);
};

const anthropicBody = (text, call) => {
	const events = [["message_start", { type: "message_start", message: { id: "msg_mock", type: "message", role: "assistant", model: "mock-1", content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 120, output_tokens: 1, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 } } }]];
	let index = 0;
	if (text) {
		events.push(["content_block_start", { type: "content_block_start", index, content_block: { type: "text", text: "" } }]);
		events.push(["content_block_delta", { type: "content_block_delta", index, delta: { type: "text_delta", text: text.slice(0, 5) } }]);
		events.push(["content_block_delta", { type: "content_block_delta", index, delta: { type: "text_delta", text: text.slice(5) } }]);
		events.push(["content_block_stop", { type: "content_block_stop", index }]);
		index++;
	}
	if (call) {
		events.push(["content_block_start", { type: "content_block_start", index, content_block: { type: "tool_use", id: "toolu_mock_0", name: "bash", input: {} } }]);
		events.push(["content_block_delta", { type: "content_block_delta", index, delta: { type: "input_json_delta", partial_json: '{"comm' } }]);
		events.push(["content_block_delta", { type: "content_block_delta", index, delta: { type: "input_json_delta", partial_json: 'and":"echo hi"}' } }]);
		events.push(["content_block_stop", { type: "content_block_stop", index }]);
	}
	events.push(["message_delta", { type: "message_delta", delta: { stop_reason: call ? "tool_use" : "end_turn", stop_sequence: null }, usage: { output_tokens: 8 } }]);
	events.push(["message_stop", { type: "message_stop" }]);
	return sse(events);
};

const googleBody = (text, call) => {
	const base = { modelVersion: "mock-1", responseId: "resp_mock" };
	const part = (parts, extra = {}) => ({ ...base, candidates: [{ content: { role: "model", parts }, index: 0, ...extra }] });
	const events = [];
	if (text) {
		events.push([null, part([{ text: text.slice(0, 5) }])]);
		events.push([null, part([{ text: text.slice(5) }])]);
	}
	if (call) {
		events.push([null, part([{ functionCall: { id: "call_0_0", name: "bash", args: { command: "echo hi" } } }])]);
	}
	events.push([null, { ...base, candidates: [{ finishReason: "STOP", index: 0 }], usageMetadata: { promptTokenCount: 120, candidatesTokenCount: 8, totalTokenCount: 128 } }]);
	return sse(events);
};

const mistralBody = (text, call) => {
	const base = { id: "cmpl-mock", object: "chat.completion.chunk", created: 0, model: "mock-1" };
	const events = [[null, { ...base, choices: [{ index: 0, delta: { role: "assistant", content: "" }, finish_reason: null }] }]];
	if (text) {
		events.push([null, { ...base, choices: [{ index: 0, delta: { content: text.slice(0, 5) }, finish_reason: null }] }]);
		events.push([null, { ...base, choices: [{ index: 0, delta: { content: text.slice(5) }, finish_reason: null }] }]);
	}
	if (call) {
		events.push([null, { ...base, choices: [{ index: 0, delta: { tool_calls: [{ id: "call00001", index: 0, function: { name: "bash", arguments: '{"comm' } }] }, finish_reason: null }] }]);
		events.push([null, { ...base, choices: [{ index: 0, delta: { tool_calls: [{ id: "call00001", index: 0, function: { name: "bash", arguments: 'and":"echo hi"}' } }] }, finish_reason: null }] }]);
	}
	events.push([null, { ...base, choices: [{ index: 0, delta: {}, finish_reason: call ? "tool_calls" : "stop" }], usage: { prompt_tokens: 120, completion_tokens: 8, total_tokens: 128 } }]);
	events.push([null, "[DONE]"]);
	return sse(events);
};

const eventFrame = (type, payload) => {
	const headers = Buffer.concat(
		Object.entries({ ":event-type": type, ":content-type": "application/json", ":message-type": "event" }).map(([name, value]) => {
			const nameBytes = Buffer.from(name);
			const valueBytes = Buffer.from(value);
			const length = Buffer.alloc(2);
			length.writeUInt16BE(valueBytes.length);
			return Buffer.concat([Buffer.from([nameBytes.length]), nameBytes, Buffer.from([7]), length, valueBytes]);
		}),
	);
	const body = Buffer.from(JSON.stringify(payload));
	const total = headers.length + body.length + 16;
	const prelude = Buffer.alloc(8);
	prelude.writeUInt32BE(total, 0);
	prelude.writeUInt32BE(headers.length, 4);
	const preludeCrc = Buffer.alloc(4);
	preludeCrc.writeUInt32BE(crc32(prelude));
	const messageCrc = Buffer.alloc(4);
	messageCrc.writeUInt32BE(crc32(Buffer.concat([prelude, preludeCrc, headers, body])));
	return Buffer.concat([prelude, preludeCrc, headers, body, messageCrc]);
};

const bedrockBody = (text, call) => {
	const frames = [eventFrame("messageStart", { role: "assistant" })];
	let index = 0;
	if (text) {
		frames.push(eventFrame("contentBlockDelta", { contentBlockIndex: index, delta: { text: text.slice(0, 5) } }));
		frames.push(eventFrame("contentBlockDelta", { contentBlockIndex: index, delta: { text: text.slice(5) } }));
		frames.push(eventFrame("contentBlockStop", { contentBlockIndex: index }));
		index++;
	}
	if (call) {
		frames.push(eventFrame("contentBlockStart", { contentBlockIndex: index, start: { toolUse: { toolUseId: "tooluse_mock_0", name: "bash" } } }));
		frames.push(eventFrame("contentBlockDelta", { contentBlockIndex: index, delta: { toolUse: { input: '{"comm' } } }));
		frames.push(eventFrame("contentBlockDelta", { contentBlockIndex: index, delta: { toolUse: { input: 'and":"echo hi"}' } } }));
		frames.push(eventFrame("contentBlockStop", { contentBlockIndex: index }));
	}
	frames.push(eventFrame("messageStop", { stopReason: call ? "tool_use" : "end_turn" }));
	frames.push(eventFrame("metadata", { usage: { inputTokens: 120, outputTokens: 8, totalTokens: 128 }, metrics: { latencyMs: 1 } }));
	return {
		headers: { "content-type": "application/vnd.amazon.eventstream", "x-amzn-requestid": "req-mock" },
		bodyBase64: Buffer.concat(frames).toString("base64"),
	};
};

const formats = [
	{ api: "openai-completions", base: "http://mock.test/v1", key: "test-key", body: completionsBody },
	{ api: "openai-responses", base: "http://mock.test/v1", key: "test-key", body: responsesBody },
	{ api: "anthropic-messages", base: "http://mock.test", key: "test-key", body: anthropicBody },
	{ api: "openai-codex-responses", base: "http://mock.test/backend-api", key: codexKey, body: responsesBody, extra: { transport: "sse" } },
	{ api: "google-generative-ai", base: "http://mock.test/v1beta", key: "test-key", body: googleBody },
	{ api: "mistral-conversations", base: "http://mock.test", key: "test-key", body: mistralBody },
	{ api: "azure-openai-responses", base: "http://mock.test/openai/v1", key: "test-key", body: responsesBody },
	{ api: "bedrock-converse-stream", base: "http://mock.test", key: "test-key", response: bedrockBody },
];

function writeScenario(format, variant, withToolResult, response, extra = {}) {
	const name = `${format.api}-${variant}`;
	const scenario = {
		name,
		api: format.api,
		model: model(format.api, "mock", format.base),
		context: context(withToolResult),
		options: { apiKey: format.key, sessionId: "00000000-0000-4000-8000-000000000001", ...(format.extra ?? {}) },
		responses: [{ status: 200, headers: { "content-type": "text/event-stream" }, ...response }],
		...extra,
	};
	writeFileSync(join(out, `${name}.json`), `${JSON.stringify(scenario, null, 2)}\n`);
}

for (const format of formats) {
	for (const [variant, withToolResult, text, call] of [
		["text", false, "Hello from mock.", false],
		["tool-call", false, "", true],
		["after-tool", true, "The command printed hi.", false],
	]) {
		writeScenario(format, variant, withToolResult, format.response ? format.response(text, call) : { body: format.body(text, call) });
	}
}

const [completions, responses, , codex] = formats;
const crlf = completionsBody("Hello from mock.", false).replaceAll("\n", "\r\n");
const split = crlf.indexOf("\r\n") + 1;
writeScenario(completions, "split-crlf", false, {
	chunks: [crlf.slice(0, split), crlf.slice(split, split + 2), crlf.slice(split + 2)],
});
writeScenario(responses, "terminal-empty-arguments", false, { body: responsesBody("", true, true) });
writeScenario(codex, "abort-before-request", false, { body: codex.body("Hello from mock.", false) }, {
	abortBeforeRequest: true,
});
console.log(`wrote ${formats.length * 3 + 3} scenarios`);
