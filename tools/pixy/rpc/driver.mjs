import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { EventEmitter, once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { trackProcessTree, waitForClose } from "../e5/process-tree.mjs";
import { usesDefaultPreamble } from "./product-prompt.mjs";
import { reverseRpcRecord } from "./product-record.mjs";
import { scenarioArgs } from "./product-args.mjs";

const mock = `http://127.0.0.1:${process.env.MOCK_LLM_PORT ?? 47431}`;
const namePattern = /^[A-Za-z0-9._-]+$/;
const uuid = /(?<![0-9a-f])[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}(?![0-9a-f])/gi;
const isoTime = /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})/gi;
const sessionTime = /\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-\d{3}Z(?=_[0-9a-f-]+\.jsonl\b)/gi;
const packagePath = /(^|[\s"'`(=])(?:[A-Za-z]:)?(?:[/\\]+[^/\\":<>\r\n]+)*?[/\\]+packages[/\\]+coding-agent(?=[/\\\s"'`)<>]|$)/g;
const defaultPromptCases = new Set(["rpc-fork", "rpc-prompt-tool", "rpc-steer-hold"]);

function normalizer(caseRoot, work) {
	const ids = new Map();
	const encodedWork = work && `--${work.replace(/^[/\\]/, "").replace(/[/\\:]/g, "-")}--`;
	function id(value) {
		if (!ids.has(value)) ids.set(value, `id#${ids.size + 1}`);
		return ids.get(value);
	}
	function normalize(value, key) {
		if (key === "durationMs" || key === "wall_time_seconds") return "<DUR>";
		if (key === "timestamp" && typeof value === "number" && Math.abs(value) >= 1e9) return "<EPOCH>";
		if (Array.isArray(value)) return value.map((item) => normalize(item));
		if (value && typeof value === "object") {
			return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, normalize(item, name)]));
		}
		if (typeof value !== "string") return value;
		if ((key === "id" || /(?:Id|_id)$/.test(key ?? "")) && /^[0-9a-f]{8}$/i.test(value)) return id(value);
		if (caseRoot) value = value.replaceAll(caseRoot, "<CASE>").replaceAll(encodedWork, "--<CASE>-work--");
		return value.replace(packagePath, "$1<PKG>/packages/coding-agent").replace(isoTime, "<TIME>").replace(sessionTime, "<TIME>").replace(uuid, id);
	}
	return normalize;
}

function field(value, path) {
	for (const key of path.split(".")) {
		if (value == null || !Object.hasOwn(value, key)) return undefined;
		value = value[key];
	}
	return value;
}

function interpolate(value, variables) {
	if (Array.isArray(value)) return value.map((item) => interpolate(item, variables));
	if (value && typeof value === "object") {
		return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, interpolate(item, variables)]));
	}
	if (typeof value !== "string") return value;
	const saved = (key) => {
		if (!variables.has(key)) throw new Error(`unknown variable ${key}`);
		return variables.get(key);
	};
	const whole = /^\{\{([^{}]+)\}\}$/.exec(value);
	return whole ? saved(whole[1]) : value.replace(/\{\{([^{}]+)\}\}/g, (_, key) => String(saved(key)));
}

function configure(caseRoot, agentDir, scenario, headers, pixy) {
	for (const [path, content] of Object.entries(scenario.files ?? {})) {
		const target = resolve(caseRoot, path);
		const relativePath = relative(caseRoot, target);
		if (!relativePath || relativePath === ".." || relativePath.startsWith(`..${sep}`) || isAbsolute(relativePath)) {
			throw new Error(`fixture path is outside the case directory: ${path}`);
		}
		mkdirSync(dirname(target), { recursive: true });
		writeFileSync(target, content);
	}
	const api = scenario.api ?? "openai-completions";
	const base64url = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
	const codexKey = `${base64url({ alg: "none" })}.${base64url({
		"https://api.openai.com/auth": { chatgpt_account_id: "acct_mock" },
		exp: 4102444800,
	})}.sig`;
	const models = { providers: { mock: {
		baseUrl: `${mock}/s/${scenario.llmScenario}`,
		api,
		apiKey: api === "openai-codex-responses" ? codexKey : "test-key",
		headers,
		models: [{ id: "mock-1", name: "Mock 1", contextWindow: 128000, maxTokens: 4096 }],
	} } };
	mkdirSync(agentDir, { recursive: true });
	writeFileSync(join(agentDir, "models.json"), `${JSON.stringify(models, null, 2)}\n`);
	const settings = { transport: "sse" };
	if (pixy) {
		settings.toolMode = "direct";
	}
	writeFileSync(join(agentDir, "settings.json"), `${JSON.stringify(settings, null, 2)}\n`);
}

function deadlineSignal(deadline, interrupted) {
	interrupted.throwIfAborted();
	const remaining = Math.ceil(deadline - performance.now());
	if (remaining <= 0) throw new Error("deadline exceeded");
	return AbortSignal.any([interrupted, AbortSignal.timeout(remaining)]);
}

function recordSessions(agentDir, records) {
	const sessions = join(agentDir, "sessions");
	if (!existsSync(sessions)) return;
	const files = readdirSync(sessions, { recursive: true, withFileTypes: true })
		.filter((entry) => entry.isFile() && entry.name.endsWith(".jsonl"))
		.map((entry) => join(entry.parentPath, entry.name)).sort();
	for (const [index, path] of files.entries()) {
		const lines = readFileSync(path, "utf8").split("\n").filter((line) => line.trim()).map((line) => JSON.parse(line));
		records.push({ k: "file", name: `${index + 1}.jsonl`, lines });
	}
}

function resolveCommand(command) {
	return command.map((arg, index) => {
		if (isAbsolute(arg) || arg.startsWith("-") || !arg.includes(sep)) return arg;
		return index === 0 || existsSync(arg) ? resolve(arg) : arg;
	});
}

async function run(scenarioPath, out, command, pixy) {
	const changes = new EventEmitter();
	const records = [];
	const variables = new Map();
	let cursor = 0;
	let child;
	let closed;
	let terminate;
	let exit;
	let streamError;
	let stderr = "";
	let failure;
	let temp;
	let caseRoot;
	let work;
	let agentDir;
	let reversePrompt = false;
	let phase = "setup";
	const controller = new AbortController();
	const interrupt = () => controller.abort(new Error("RPC run interrupted"));
	process.on("SIGINT", interrupt);
	process.on("SIGTERM", interrupt);

	function streamFailed(error) {
		streamError ??= error;
		changes.emit("change");
	}
	function assertRunning() {
		if (streamError) throw streamError;
		if (exit) throw new Error(`RPC process exited early (${exit.signal ?? exit.code})`);
	}
	async function waitFor(condition, signal) {
		while (true) {
			signal.throwIfAborted();
			if (streamError) throw streamError;
			while (cursor < records.length) {
				const value = records[cursor++].value;
				if (value?.type !== condition.type || (condition.command !== undefined && value.command !== condition.command)) continue;
				if (!Object.entries(condition.match ?? {}).every(([path, expected]) => isDeepStrictEqual(field(value, path), expected))) continue;
				for (const [variable, path] of Object.entries(condition.saveAs ?? {})) {
					const saved = field(value, path);
					if (saved === undefined) throw new Error(`cannot save ${variable}: missing ${path}`);
					variables.set(variable, saved);
				}
				return;
			}
			assertRunning();
			await once(changes, "change", { signal });
		}
	}
	function onLine(line) {
		try {
			records.push({ k: "out", value: JSON.parse(line) });
			changes.emit("change");
		} catch {
			streamFailed(new Error(`invalid RPC stdout JSONL: ${line.slice(0, 300)}`));
		}
	}

	try {
		const started = performance.now();
		const scenario = JSON.parse(readFileSync(scenarioPath, "utf8"));
		if (typeof scenario.llmScenario !== "string" || !namePattern.test(scenario.llmScenario) || [".", ".."].includes(scenario.llmScenario)) {
			throw new Error("invalid llmScenario");
		}
		const timeoutMs = scenario.timeoutMs ?? 60000;
		if (!Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 2147483647) throw new Error("invalid timeoutMs");
		const deadline = started + timeoutMs;
		const headers = scenario.steps.some((step) => Object.hasOwn(step, "release")) ? { "x-mock-llm-run": randomUUID() } : undefined;
		temp = mkdtempSync(join(tmpdir(), "pixy-rpc-"));
		caseRoot = realpathSync(temp);
		work = join(caseRoot, "work");
		const home = join(caseRoot, "home");
		agentDir = join(home, ".pixy", "agent");
		mkdirSync(work);
		configure(caseRoot, agentDir, scenario, headers, pixy);
		deadlineSignal(deadline, controller.signal);
		const [executable, ...args] = resolveCommand(command);
		const childArgs = [...args, "--mode", "rpc", "--model", "mock/mock-1", ...scenarioArgs(scenario.args ?? [], pixy)];
		const endOfOptions = childArgs.indexOf("--");
		const options = endOfOptions < 0 ? childArgs : childArgs.slice(0, endOfOptions);
		reversePrompt = pixy && defaultPromptCases.has(scenario.name)
			&& !options.includes("--system-prompt") && usesDefaultPreamble(work, agentDir);
		const env = { ...process.env, HOME: home, USERPROFILE: home, PIXY_CODING_AGENT_DIR: agentDir };
		delete env.PIXY_CODING_AGENT_SESSION_DIR;
		child = spawn(executable, childArgs, { cwd: work, env, detached: process.platform !== "win32" });
		terminate = process.platform === "win32" ? () => child.kill("SIGKILL") : trackProcessTree(child);
		let partial = "";
		child.stdout.setEncoding("utf8");
		child.stdout.on("data", (chunk) => {
			const lines = (partial + chunk).split("\n");
			partial = lines.pop();
			for (const line of lines) onLine(line);
		});
		child.stdout.on("end", () => { if (partial) onLine(partial); });
		child.stderr.setEncoding("utf8");
		child.stderr.on("data", (chunk) => { stderr = (stderr + chunk).slice(-8192); });
		for (const source of [child, child.stdin, child.stdout, child.stderr]) source.on("error", streamFailed);
		closed = new Promise((resolve) => child.once("close", (code, signal) => {
			exit = { code, signal };
			changes.emit("change");
			resolve(true);
		}));
		for (const [index, step] of scenario.steps.entries()) {
			phase = `step ${index + 1} (${Object.keys(step).join(", ")})`;
			const signal = deadlineSignal(deadline, controller.signal);
			if (Object.hasOwn(step, "send")) {
				assertRunning();
				if (child.stdin.writableEnded) throw new Error("stdin is closed");
				const message = interpolate(step.send, variables);
				if (!Object.hasOwn(message, "id")) message.id = `s${index + 1}`;
				if (!child.stdin.write(`${JSON.stringify(message)}\n`)) await once(child.stdin, "drain", { signal });
			} else if (Object.hasOwn(step, "waitFor")) {
				await waitFor(step.waitFor, signal);
			} else if (Object.hasOwn(step, "release")) {
				assertRunning();
				if (typeof step.release !== "string" || !step.release || [".", ".."].includes(step.release)) throw new Error("invalid release key");
				const url = `${mock}/release/${scenario.llmScenario}/${encodeURIComponent(step.release)}`;
				const response = await fetch(url, { method: "POST", headers, signal });
				const body = await response.text();
				if (!response.ok) throw new Error(`release returned HTTP ${response.status}: ${body}`);
			} else if (step.closeStdin === true) {
				child.stdin.end();
			} else {
				throw new Error("unknown step");
			}
		}
		phase = "shutdown";
		const signal = deadlineSignal(deadline, controller.signal);
		if (!child.stdin.writableEnded) child.stdin.end();
		while (!exit) await once(changes, "change", { signal });
		if (streamError) throw streamError;
		if (exit.code !== 0 || exit.signal) throw new Error(`RPC process exited with ${exit.signal ?? exit.code}`);
	} catch (error) {
		const cause = ["AbortError", "TimeoutError"].includes(error.name) ? "deadline exceeded" : error.message;
		failure = `${phase}: ${cause}`;
	} finally {
		if (child) {
			try {
				await terminate();
				if (!await waitForClose(closed)) throw new Error("Could not confirm RPC output closed");
			} catch (error) {
				failure = [failure, `cleanup: ${error.message}`].filter(Boolean).join("\n");
			} finally {
				child.stdin.destroy();
				child.stdout.destroy();
				child.stderr.destroy();
			}
		}
		process.off("SIGINT", interrupt);
		process.off("SIGTERM", interrupt);
	}
	const exitRecord = { k: "exit", code: exit?.code ?? child?.exitCode ?? null, signal: exit?.signal ?? child?.signalCode ?? null };
	records.push(exitRecord);
	try {
		if (agentDir) recordSessions(agentDir, records);
	} catch (error) {
		failure = [failure, `sessions: ${error.message}`].filter(Boolean).join("\n");
	}
	if (failure) exitRecord.error = failure;
	try {
		const normalize = normalizer(caseRoot, work);
		mkdirSync(dirname(out), { recursive: true });
		writeFileSync(out, records.map((record) => JSON.stringify(normalize(reversePrompt ? reverseRpcRecord(record) : record))).join("\n") + "\n");
	} finally {
		if (temp) rmSync(temp, { recursive: true, force: true });
	}
	if (failure) {
		console.error(failure);
		if (stderr.trim()) console.error(stderr.trimEnd());
		process.exitCode = 1;
	}
}

const args = process.argv.slice(2);
const pixy = args[0] === "--pixy";
if (pixy) args.shift();
const separator = args.indexOf("--");
const options = separator < 0 ? [] : args.slice(0, separator);
const flags = new Map();
for (let i = 0; i < options.length; i += 2) flags.set(options[i], options[i + 1]);
if (options.length !== 4 || !flags.get("--scenario") || !flags.get("--out") || separator + 1 >= args.length) {
	console.error("usage: node tools/pixy/rpc/driver.mjs [--pixy] --scenario <file> --out <file> -- <command...>");
	process.exitCode = 2;
} else {
	await run(flags.get("--scenario"), flags.get("--out"), args.slice(separator + 1), pixy);
}
