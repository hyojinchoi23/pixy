#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { normalizeRun } from "./normalize.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..", "..", "..", "..");
const casesDir = join(root, "rust", "app-cases");
const expectedDir = join(root, "rust", "diff-cases", "system-prompt");
const manifest = join(root, "crates", "core", "Cargo.toml");
const filter = process.argv[2];

function packageDir() {
	const local = join(root, "packages", "coding-agent");
	if (existsSync(join(local, "dist"))) return local;
	const common = execFileSync("git", ["rev-parse", "--path-format=absolute", "--git-common-dir"], { cwd: root, encoding: "utf8" }).trim();
	return join(dirname(common), "packages", "coding-agent");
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
		const expectedKeys = Object.keys(expected);
		const actualKeys = Object.keys(actual);
		for (const key of new Set([...expectedKeys, ...actualKeys])) {
			if (!(key in expected)) out.push(`${path}.${key}: missing in original, Rust has ${JSON.stringify(actual[key])}`);
			else if (!(key in actual)) out.push(`${path}.${key}: missing in Rust, original has ${JSON.stringify(expected[key])}`);
			else differences(expected[key], actual[key], `${path}.${key}`, out);
		}
		if (out.length === 0 && expectedKeys.join("\0") !== actualKeys.join("\0")) {
			out.push(`${path}: key order ${JSON.stringify(expectedKeys)} != ${JSON.stringify(actualKeys)}`);
		}
		return out;
	}
	if (expected !== actual) out.push(`${path}: ${JSON.stringify(expected)} != ${JSON.stringify(actual)}`);
	return out;
}

const pkg = packageDir();
let passed = 0;
let total = 0;
for (const entry of readdirSync(casesDir).filter((name) => name.endsWith(".in")).sort()) {
	const name = entry.slice(0, -".in".length);
	if (filter && !name.startsWith(filter)) continue;
	total++;
	const expected = JSON.parse(readFileSync(join(expectedDir, `${name}.json`), "utf8"));
	const sandbox = realpathSync(mkdtempSync(join(tmpdir(), "pixy-system-prompt-")));
	try {
		cpSync(join(casesDir, entry), sandbox, { recursive: true });
		const raw = execFileSync("cargo", ["run", "--quiet", "--manifest-path", manifest, "--example", "diff_system_prompt", "--", sandbox, pkg], {
			cwd: root,
			encoding: "utf8",
			stdio: ["ignore", "pipe", "inherit"],
			maxBuffer: 64 * 1024 * 1024,
		});
		const actual = normalizeRun(JSON.parse(raw), { sandbox, packageDir: pkg });
		const diff = differences(expected, actual);
		if (diff.length === 0) {
			passed++;
			console.log(`pass ${name}`);
		} else {
			console.log(`FAIL ${name}\n  ${diff.join("\n  ")}`);
		}
	} catch (error) {
		console.log(`FAIL ${name}: Rust runner failed: ${error.message.split("\n")[0]}`);
	} finally {
		rmSync(sandbox, { recursive: true, force: true });
	}
}
console.log(`${passed}/${total} system-prompt cases match`);
process.exitCode = total > 0 && passed === total ? 0 : 1;
