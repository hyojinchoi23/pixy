#!/usr/bin/env node
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { normalizeRun } from "./normalize.mjs";
import { referenceOutput } from "../reference.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..", "..", "..", "..");
const scenarioDir = join(here, "scenarios");
const outDir = referenceOutput();
const upstreamRoot = resolve(process.env.PI_UPSTREAM_ROOT ?? root);
const loadApi = (api) => import(pathToFileURL(join(upstreamRoot, "packages", "ai", "dist", "api", `${api}.js`)).href);

function fakeFetch(responses, requests) {
	let index = 0;
	return async (input, init = {}) => {
		init.signal?.throwIfAborted();
		const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
		const headers = {};
		new Headers(init.headers ?? {}).forEach((value, key) => {
			headers[key] = value;
		});
		let body = init.body ?? null;
		if (typeof body === "string") {
			try {
				body = JSON.parse(body);
			} catch {}
		}
		requests.push({ method: init.method ?? "GET", url, headers, body });
		const response = responses[Math.min(index, responses.length - 1)];
		index++;
		const bodyStream = response.chunks === undefined ? response.body : new ReadableStream({
			start(controller) {
				for (const chunk of response.chunks) controller.enqueue(new TextEncoder().encode(chunk));
				controller.close();
			},
		});
		return new Response(bodyStream, {
			status: response.status ?? 200,
			headers: response.headers ?? { "content-type": "text/event-stream" },
		});
	};
}

function startAwsMock(responses, requests) {
	let index = 0;
	const server = createServer((request, response) => {
		const chunks = [];
		request.on("data", (chunk) => chunks.push(chunk));
		request.on("end", () => {
			const text = Buffer.concat(chunks).toString("utf8");
			let body = text;
			try {
				body = JSON.parse(text);
			} catch {}
			requests.push({ method: request.method, url: request.url, headers: { ...request.headers }, body });
			const recorded = responses[Math.min(index, responses.length - 1)];
			index++;
			response.writeHead(recorded.status ?? 200, recorded.headers ?? {});
			response.end(Buffer.from(recorded.bodyBase64 ?? "", "base64"));
		});
	});
	return new Promise((resolve, reject) => {
		server.once("error", reject);
		server.listen(0, "127.0.0.1", () => resolve(server));
	});
}

async function runBedrockScenario(scenario) {
	for (const name of Object.keys(process.env)) {
		if (name.startsWith("AWS_") || /proxy/i.test(name)) delete process.env[name];
	}
	const module = await loadApi(scenario.api);
	const requests = [];
	const server = await startAwsMock(scenario.responses, requests);
	const proxyUrl = `http://127.0.0.1:${server.address().port}`;
	const options = { ...(scenario.options ?? {}), env: { HTTP_PROXY: proxyUrl, AWS_BEDROCK_FORCE_HTTP1: "1" } };
	const run = scenario.simple ? module.streamSimple : module.stream;
	const events = [];
	let result;
	let error;
	try {
		const stream = run(scenario.model, scenario.context, options);
		for await (const event of stream) events.push(event);
		result = await stream.result();
	} catch (caught) {
		error = { name: caught?.name, message: caught?.message ?? String(caught) };
	}
	await new Promise((resolve) => server.close(resolve));
	return normalizeRun({ requests, events, result, error });
}

async function runScenario(scenario) {
	if (scenario.api === "bedrock-converse-stream") return runBedrockScenario(scenario);
	const module = await loadApi(scenario.api);
	const requests = [];
	const options = { ...(scenario.options ?? {}), fetch: fakeFetch(scenario.responses, requests) };
	if (scenario.abortBeforeRequest) {
		options.signal = AbortSignal.abort();
	}
	const run = scenario.simple ? module.streamSimple : module.stream;
	const events = [];
	let result;
	let error;
	try {
		const stream = run(scenario.model, scenario.context, options);
		for await (const event of stream) events.push(event);
		result = await stream.result();
	} catch (caught) {
		error = { name: caught?.name, message: caught?.message ?? String(caught) };
	}
	return normalizeRun({ requests, events, result, error });
}

mkdirSync(outDir, { recursive: true });
const prefix = process.argv[3];
for (const file of readdirSync(scenarioDir).filter((f) => f.endsWith(".json")).sort()) {
	const scenario = JSON.parse(readFileSync(join(scenarioDir, file), "utf8"));
	if (prefix && !scenario.name.startsWith(prefix)) continue;
	const output = await runScenario(scenario);
	writeFileSync(join(outDir, `${scenario.name}.json`), `${JSON.stringify(output, null, 2)}\n`);
	console.log(`${scenario.name}: ${output.events.length} events, ${output.requests.length} request(s)${output.error ? `, error ${output.error.message}` : ""}`);
}
