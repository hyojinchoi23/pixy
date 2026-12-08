import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

export function compareWithReference(here, expectedDir, compare) {
	const args = process.argv.slice(2);
	const upstream = args[0] === "--upstream";
	if (upstream) args.shift();
	if (args.length > 1 || args[0]?.startsWith("--")) {
		throw new Error("usage: compare.mjs [--upstream] [case-prefix]");
	}
	if (!upstream) return compare(args[0], expectedDir);
	const temporary = mkdtempSync(join(tmpdir(), "pixy-diff-reference-"));
	try {
		execFileSync(process.execPath, [join(here, "run-ts.mjs"), temporary, ...args], { stdio: "inherit" });
		return compare(args[0], temporary);
	} finally {
		rmSync(temporary, { recursive: true, force: true });
	}
}

export function referenceOutput() {
	if (!process.argv[2]) throw new Error("usage: run-ts.mjs <output-dir>");
	return resolve(process.argv[2]);
}
