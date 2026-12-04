#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { originalName, productName } from "../../identity/names.mjs";
import { normalizeRun } from "./normalize.mjs";
import { isMain } from "../../is-main.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..", "..", "..", "..");
const scenarioDir = join(here, "scenarios");
const expectedDir = join(root, "rust", "diff-cases", "ai-stream");
const manifest = join(root, "crates", "ai", "Cargo.toml");

function hasOriginator(headers) {
	return Object.keys(headers ?? {}).some((name) => name.toLowerCase() === "originator");
}

export function compareRun(expected, run, scenario) {
	const actual = normalizeRun(run);
	if (scenario.api === "openai-codex-responses"
		&& !hasOriginator(scenario.model?.headers) && !hasOriginator(scenario.options?.headers)) {
		const id = "provider.defaultOriginator";
		for (const [index, { headers }] of actual.requests.entries()) {
			if (expected.requests[index]?.headers.originator !== originalName(id)) continue;
			const mismatch = differences(productName(id), headers.originator, `$.requests[${index}].headers.originator`);
			if (mismatch.length) return mismatch;
			headers.originator = originalName(id);
		}
	}
	return differences(expected, actual);
}

function differences(expected, actual, path = "$", out = []) {
	if (out.length >= 20) return out;
	if (Array.isArray(expected) || Array.isArray(actual)) {
		if (!Array.isArray(expected) || !Array.isArray(actual)) out.push(`${path}: ${JSON.stringify(expected)} != ${JSON.stringify(actual)}`);
		else {
			if (expected.length !== actual.length) out.push(`${path}.length: ${expected.length} != ${actual.length}`);
			for (let i = 0; i < Math.min(expected.length, actual.length); i++) differences(expected[i], actual[i], `${path}[${i}]`, out);
		}
		return out;
	}
	if (expected && actual && typeof expected === "object" && typeof actual === "object") {
		for (const key of new Set([...Object.keys(expected), ...Object.keys(actual)])) {
			if (!(key in expected)) out.push(`${path}.${key}: missing in original, Rust has ${JSON.stringify(actual[key])}`);
			else if (!(key in actual)) out.push(`${path}.${key}: missing in Rust, original has ${JSON.stringify(expected[key])}`);
			else differences(expected[key], actual[key], `${path}.${key}`, out);
		}
		return out;
	}
	if (expected !== actual) out.push(`${path}: ${JSON.stringify(expected)} != ${JSON.stringify(actual)}`);
	return out;
}

function main(filter) {
	let passed = 0;
	let total = 0;
	for (const file of readdirSync(scenarioDir).filter((f) => f.endsWith(".json")).sort()) {
		const scenario = JSON.parse(readFileSync(join(scenarioDir, file), "utf8"));
		if (filter && !scenario.name.startsWith(filter)) continue;
		total++;
		const expected = JSON.parse(readFileSync(join(expectedDir, `${scenario.name}.json`), "utf8"));
		let diff;
		try {
			const raw = execFileSync("cargo", ["run", "--quiet", "--manifest-path", manifest, "--example", "diff_ai_stream", "--", join(scenarioDir, file)], {
				encoding: "utf8",
				stdio: ["ignore", "pipe", "inherit"],
				maxBuffer: 64 * 1024 * 1024,
			});
			diff = compareRun(expected, JSON.parse(raw), scenario);
		} catch (error) {
			console.log(`FAIL ${scenario.name}: Rust runner failed: ${error.message.split("\n")[0]}`);
			continue;
		}
		if (diff.length === 0) {
			passed++;
			console.log(`pass ${scenario.name}`);
		} else {
			console.log(`FAIL ${scenario.name}\n  ${diff.join("\n  ")}`);
		}
	}
	console.log(`${passed}/${total} ai-stream scenarios match`);
	process.exitCode = total > 0 && passed === total ? 0 : 1;
}

if (isMain(import.meta.url)) {
	main(process.argv[2]);
}
