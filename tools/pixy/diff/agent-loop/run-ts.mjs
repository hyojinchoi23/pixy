import { mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { setImmediate as drainEvents } from "node:timers/promises";
import { fileURLToPath, pathToFileURL } from "node:url";
import { normalizeRun } from "./normalize.mjs";
import { referenceOutput } from "../reference.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../../../..");
const scenarioDir = join(here, "scenarios");
const outDir = referenceOutput();
const upstreamRoot = resolve(process.env.PI_UPSTREAM_ROOT ?? root);
const [{ agentLoop, agentLoopContinue }, { createAssistantMessageEventStream }] = await Promise.all([
	import(pathToFileURL(join(upstreamRoot, "packages", "agent", "dist", "agent-loop.js")).href),
	import(pathToFileURL(join(upstreamRoot, "packages", "ai", "dist", "utils", "event-stream.js")).href),
]);
const timestamp = 1_700_000_000_000;
const llmRoles = new Set(["system", "user", "assistant", "toolResult"]);

function snapshot(value) {
	return JSON.parse(JSON.stringify(value, (_key, item) =>
		item instanceof AbortSignal ? { aborted: item.aborted } : item,
	));
}

function assistantMessage(model, fields) {
	return {
		role: "assistant",
		content: [],
		api: model.api,
		provider: model.provider,
		model: model.id,
		usage: {
			input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
		},
		stopReason: "stop",
		timestamp,
		...structuredClone(fields),
	};
}

function scriptedStream(script, model, signal) {
	const stream = createAssistantMessageEventStream();
	const final = assistantMessage(model, script.final);
	let partial;
	const abort = () => stream.push({
		type: "error",
		reason: "aborted",
		error: assistantMessage(model, {
			content: partial?.content ?? [],
			errorMessage: "Request was aborted",
			...script.onAbort,
			stopReason: "aborted",
		}),
	});
	void (async () => {
		for (const entry of script.events) {
			await drainEvents();
			if (signal?.aborted) return abort();
			const { partial: fields, ...event } = structuredClone(entry);
			if (event.type === "done") return stream.push({ ...event, message: final });
			if (event.type === "error") return stream.push({ ...event, error: final });
			partial = assistantMessage(model, fields);
			stream.push({ ...event, partial });
		}
		await drainEvents();
		if (signal?.aborted) return abort();
		stream.end(final);
	})();
	return stream;
}

function toolCompletions() {
	const waiting = [];
	let active;
	const releaseNext = () => {
		waiting.sort((a, b) => a.order - b.order);
		active = waiting.shift();
		active.release();
	};
	return {
		wait(id, order, settled) {
			return new Promise((release) => {
				waiting.push({ id, order, settled, release });
				if (waiting.length === 1 && !active) setImmediate(releaseNext);
			});
		},
		complete(id) {
			if (active?.id !== id) return;
			active.settled();
			active = undefined;
			if (waiting.length > 0) setImmediate(releaseNext);
		},
	};
}

function buildContext(input, fallback, execute) {
	const messages = [...(input.messages ?? fallback?.messages ?? [])];
	if (input.systemPrompt !== undefined) {
		messages.unshift({ role: "system", content: input.systemPrompt, timestamp });
	}
	const tools = input.tools?.map((tool) => ({ ...tool, execute })) ?? fallback?.tools;
	return { messages, ...(tools === undefined ? {} : { tools }) };
}

function buildConfig(scenario, trace, execute) {
	const config = { ...scenario.config, model: scenario.model };
	const addHook = (name, behavior) => {
		let calls = 0;
		config[name] = async (...args) => {
			const call = ++calls;
			const entry = snapshot({ kind: "hook", name, args });
			await drainEvents();
			trace.push(entry);
			return behavior(args, call);
		};
	};
	addHook("convertToLlm", ([messages]) => messages.filter((message) => llmRoles.has(message.role)));
	const behaviors = {
		beforeToolCall: (table, [{ toolCall, args }]) => {
			const { args: changes, ...decision } = table[toolCall.id] ?? {};
			Object.assign(args, changes);
			return decision;
		},
		afterToolCall: (table, [{ toolCall }]) => table[toolCall.id],
		transformContext: ({ start, end }, [messages]) => messages.slice(start, end),
		finishTurn: (table, _args, call) => table[call],
		prepareNextTurn: (table, [{ context }], call) => {
			const update = table[call];
			if (!update?.context) return update;
			return { ...update, context: buildContext(update.context, context, execute) };
		},
		getSteeringMessages: (table, _args, call) => table[call] ?? [],
		getFollowUpMessages: (table, _args, call) => table[call] ?? [],
	};
	for (const [name, table] of Object.entries(scenario.hooks ?? {})) {
		if (!Object.hasOwn(behaviors, name)) throw new Error(`Unknown hook: ${name}`);
		addHook(name, (args, call) => behaviors[name](table, args, call));
	}
	return config;
}

async function runScenario(scenario) {
	const trace = [];
	const problems = [];
	const controller = new AbortController();
	const completions = toolCompletions();
	const execute = async (id, _args, _signal, onUpdate) => {
		const action = scenario.toolActions?.[id];
		if (!action) {
			const message = `No tool action for ${id}`;
			problems.push(message);
			throw new Error(message);
		}
		for (const update of action.updates ?? []) onUpdate(update);
		await completions.wait(id, action.completionOrder ?? Number.MAX_SAFE_INTEGER, () => {
			for (const update of action.lateUpdates ?? []) onUpdate(update);
		});
		if (action.error !== undefined) throw new Error(action.error);
		return structuredClone(action.result);
	};
	const config = buildConfig(scenario, trace, execute);
	const context = buildContext(scenario.context, undefined, execute);
	let calls = 0;
	const streamFn = (model, context, { signal, ...options }) => {
		trace.push(snapshot({ kind: "stream", model, context, options }));
		const script = scenario.streams[calls++];
		if (script) return scriptedStream(script, model, signal);
		const errorMessage = `No stream script for call ${calls}`;
		problems.push(errorMessage);
		return scriptedStream({
			events: [{ type: "error", reason: "error" }],
			final: { stopReason: "error", errorMessage },
		}, model, signal);
	};
	let messages;
	let error;
	let eventCount = 0;
	try {
		const stream = scenario.continue
			? agentLoopContinue(context, config, controller.signal, streamFn)
			: agentLoop(scenario.prompts, context, config, controller.signal, streamFn);
		for await (const event of stream) {
			trace.push(snapshot({ kind: "event", event }));
			if (++eventCount === scenario.abortAfterEvent) controller.abort();
			if (event.type === "tool_execution_end") completions.complete(event.toolCallId);
		}
		messages = await stream.result();
	} catch (caught) {
		error = { name: caught.name, message: caught.message };
	}
	if (calls < scenario.streams.length) problems.push(`Used ${calls} of ${scenario.streams.length} stream scripts`);
	if (scenario.abortAfterEvent !== undefined && !controller.signal.aborted) {
		problems.push(`Abort event ${scenario.abortAfterEvent} was not reached`);
	}
	if (problems.length > 0) throw new Error(`${scenario.name}: ${problems.join(", ")}`);
	return normalizeRun({ trace, messages, error });
}

mkdirSync(outDir, { recursive: true });
const prefix = process.argv[3];
for (const file of readdirSync(scenarioDir).filter((file) => file.endsWith(".json")).sort()) {
	const scenario = JSON.parse(readFileSync(join(scenarioDir, file), "utf8"));
	if (prefix && !scenario.name.startsWith(prefix)) continue;
	const output = await runScenario(scenario);
	writeFileSync(join(outDir, `${scenario.name}.json`), `${JSON.stringify(output, null, 2)}\n`);
	const lastMessage = output.messages?.at(-1);
	const issue = output.error?.message ?? lastMessage?.errorMessage;
	console.log(`${scenario.name}: ${output.trace.length} trace entries${issue ? `, ${issue}` : ""}`);
}
