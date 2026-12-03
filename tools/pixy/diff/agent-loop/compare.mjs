import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { normalizeRun } from "./normalize.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../../../..");
const scenarioDir = join(here, "scenarios");
const expectedDir = join(root, "rust", "diff-cases", "agent-loop");
const manifest = join(root, "crates", "agent", "Cargo.toml");
const filter = process.argv[2];

function firstDifference(expected, actual, path = "$") {
	if (isDeepStrictEqual(expected, actual)) return;
	if (Array.isArray(expected) && Array.isArray(actual)) {
		if (expected.length !== actual.length) return `${path}.length: ${expected.length} != ${actual.length}`;
		for (let i = 0; i < expected.length; i++) {
			const diff = firstDifference(expected[i], actual[i], `${path}[${i}]`);
			if (diff) return diff;
		}
	} else if (expected && actual && typeof expected === "object" && typeof actual === "object"
		&& !Array.isArray(expected) && !Array.isArray(actual)) {
		for (const key of new Set([...Object.keys(expected), ...Object.keys(actual)])) {
			const diff = firstDifference(expected[key], actual[key], `${path}.${key}`);
			if (diff) return diff;
		}
	}
	return `${path}: ${JSON.stringify(expected)} != ${JSON.stringify(actual)}`;
}

let passed = 0;
let total = 0;
for (const file of readdirSync(scenarioDir).filter((file) => file.endsWith(".json")).sort()) {
	const scenarioPath = join(scenarioDir, file);
	const { name } = JSON.parse(readFileSync(scenarioPath, "utf8"));
	if (filter && !name.startsWith(filter)) continue;
	total++;
	const expected = JSON.parse(readFileSync(join(expectedDir, `${name}.json`), "utf8"));
	let actual;
	try {
		const raw = execFileSync("cargo", ["run", "--quiet", "--manifest-path", manifest, "--example", "diff_agent_loop", "--", scenarioPath], {
			cwd: root,
			encoding: "utf8",
			stdio: ["ignore", "pipe", "inherit"],
			maxBuffer: 64 * 1024 * 1024,
		});
		actual = normalizeRun(JSON.parse(raw));
	} catch (error) {
		console.log(`FAIL ${name}: Rust runner failed: ${error.message.split("\n")[0]}`);
		continue;
	}
	const diff = firstDifference(expected, actual);
	if (diff) {
		console.log(`FAIL ${name}\n  ${diff}`);
	} else {
		passed++;
		console.log(`pass ${name}`);
	}
}
console.log(`${passed}/${total} agent-loop scenarios match`);
process.exitCode = total > 0 && passed === total ? 0 : 1;
