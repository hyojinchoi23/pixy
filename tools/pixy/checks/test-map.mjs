#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const renameMap = JSON.parse(readFileSync(join(root, "tools", "pixy", "rename-map.json"), "utf8"));

function walk(dir, out = []) {
	if (!existsSync(dir)) return out;
	for (const name of readdirSync(dir)) {
		if (name === "target") continue;
		const path = join(dir, name);
		if (statSync(path).isDirectory()) walk(path, out);
		else if (path.endsWith(".rs")) out.push(path);
	}
	return out;
}

function rustTests(crateDir) {
	const names = new Set();
	for (const file of [...walk(join(crateDir, "tests")), ...walk(join(crateDir, "src"))]) {
		const rel = relative(crateDir, file).split(sep).join("/");
		const text = readFileSync(file, "utf8");
		for (const match of text.matchAll(/#\[(?:tokio::)?test[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:pub\s+)?(?:async\s+)?fn\s+(\w+)/g)) {
			names.add(`${rel}::${match[1]}`);
			if (rel.startsWith("tests/")) {
				const modulePath = rel.slice("tests/".length).replace(/\/mod\.rs$|\.rs$/, "").split("/").join("::");
				names.add(`${modulePath}::${match[1]}`);
			}
		}
	}
	return names;
}

function moduleFiles(file, text) {
	const dir = dirname(file);
	const base = file.endsWith("main.rs") || file.endsWith("mod.rs") || file.endsWith("lib.rs") ? dir : join(dir, file.slice(dir.length + 1, -3));
	const found = [];
	for (const match of text.matchAll(/^[ \t]*((?:#\[[^\]]*\][ \t]*\r?\n?[ \t]*)*)(?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+(\w+)[ \t]*;/gm)) {
		const pathAttr = /#\[\s*path\s*=\s*"([^"]+)"/.exec(match[1]);
		const candidates = pathAttr ? [join(dir, pathAttr[1])] : [join(base, `${match[2]}.rs`), join(base, match[2], "mod.rs")];
		const resolved = candidates.find((candidate) => existsSync(candidate));
		found.push(resolved ?? candidates[0]);
	}
	return found;
}

function unregisteredTestModules(crateDir) {
	const problems = [];
	const testsDir = join(crateDir, "tests");
	if (!existsSync(testsDir)) return problems;
	for (const entry of readdirSync(testsDir)) {
		const binaryDir = join(testsDir, entry);
		const mainFile = join(binaryDir, "main.rs");
		if (!statSync(binaryDir).isDirectory() || !existsSync(mainFile)) continue;
		const reachable = new Set([mainFile]);
		const queue = [mainFile];
		while (queue.length > 0) {
			const file = queue.pop();
			for (const child of moduleFiles(file, readFileSync(file, "utf8"))) {
				if (!reachable.has(child) && existsSync(child)) {
					reachable.add(child);
					queue.push(child);
				}
			}
		}
		for (const file of walk(binaryDir)) {
			if (!reachable.has(file)) {
				problems.push(`${relative(root, file).split(sep).join("/")}: tests/${entry}/main.rs에서 mod로 이어지지 않음(Cargo가 실행하지 않는 시험)`);
			}
		}
	}
	return problems;
}

function usesNodeTest(packageDir) {
	const pkg = JSON.parse(readFileSync(join(packageDir, "package.json"), "utf8"));
	return /^node\s+--test\b/.test(pkg.scripts?.test ?? "");
}

function listTests(packageDir, scope) {
	if (!usesNodeTest(packageDir)) {
		return execFileSync("npx", ["vitest", "list", "--json"], {
			cwd: packageDir,
			encoding: "utf8",
			stdio: ["ignore", "pipe", "ignore"],
			maxBuffer: 64 * 1024 * 1024,
		});
	}
	const files = scope ? [...scope] : readdirSync(join(packageDir, "test")).filter((f) => f.endsWith(".test.ts")).map((f) => `test/${f}`);
	const reporter = join(dirname(fileURLToPath(import.meta.url)), "node-test-names.mjs");
	return execFileSync(process.execPath, ["--test", `--test-reporter=${reporter}`, "--test-reporter-destination=stdout", ...files], {
		cwd: packageDir,
		encoding: "utf8",
		stdio: ["ignore", "pipe", "ignore"],
		maxBuffer: 64 * 1024 * 1024,
	});
}

const cacheDir = join(root, "tools", "pixy", ".cache", "test-map");

function sourceKey(packageDir, scope) {
	const git = (args) => execFileSync("git", args, { cwd: packageDir, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
	if (git(["status", "--porcelain", "--", "."]).trim()) return undefined;
	return createHash("sha256")
		.update(JSON.stringify(scope && usesNodeTest(packageDir) ? [...scope].sort() : null))
		.update(git(["ls-files", "-s", "--", "."]))
		.digest("hex");
}

function cachedListTests(packageDir, scope) {
	const key = process.argv.includes("--no-cache") ? undefined : sourceKey(packageDir, scope);
	const cacheFile = key && join(cacheDir, `${relative(root, packageDir).split(sep).join("_")}-${key}.json`);
	if (cacheFile && existsSync(cacheFile)) return readFileSync(cacheFile, "utf8");
	let output;
	let complete = true;
	try {
		output = listTests(packageDir, scope);
	} catch (error) {
		if (typeof error.stdout !== "string" || !error.stdout.trim()) throw error;
		output = error.stdout;
		complete = false;
	}
	output = JSON.stringify(
		JSON.parse(output).map((entry) => ({ ...entry, file: relative(packageDir, entry.file).split(sep).join("/") })),
	);
	if (cacheFile && complete) {
		mkdirSync(cacheDir, { recursive: true });
		writeFileSync(cacheFile, output);
	}
	return output;
}

function originalTests(packageDir, scope) {
	const output = cachedListTests(packageDir, scope);
	const byFile = new Map();
	for (const entry of JSON.parse(output)) {
		const file = isAbsolute(entry.file) ? relative(packageDir, entry.file).split(sep).join("/") : entry.file;
		if (!byFile.has(file)) byFile.set(file, new Set());
		byFile.get(file).add(entry.name.replace(/file:\/\/\/[^ ]*?\/packages\//g, "file://<ROOT>/packages/"));
	}
	return byFile;
}

const problems = [];
const deferred = [];
let checked = 0;
for (const [original, entry] of Object.entries(renameMap.packages)) {
	const name = entry.crate;
	const crateDir = join(root, entry.dir);
	const mapPath = join(crateDir, "test-map.json");
	if (!existsSync(mapPath)) {
		if (existsSync(join(crateDir, "Cargo.toml"))) problems.push(`${name}: ${entry.dir}/test-map.json 없음(이식한 패키지는 시험 대응표가 있어야 함)`);
		continue;
	}
	problems.push(...unregisteredTestModules(crateDir));
	const packageDir = join(root, "packages", original);
	if (!existsSync(packageDir)) {
		problems.push(`${name}: packages/${original} 없음`);
		continue;
	}
	const map = JSON.parse(readFileSync(mapPath, "utf8"));
	const scope = Array.isArray(map.$scope) ? new Set(map.$scope) : undefined;
	delete map.$scope;
	const originals = new Map([...originalTests(packageDir, scope)].filter(([file]) => !scope || scope.has(file)));
	if (scope) {
		for (const file of scope) if (!originals.has(file)) problems.push(`${name}: $scope의 시험 파일이 원본에 없음: ${file}`);
	}
	const tests = rustTests(crateDir);
	for (const [file, names] of originals) {
		const entries = map[file] ?? {};
		for (const testName of names) {
			checked++;
			const target = entries[testName];
			if (target === undefined) problems.push(`${name}: ${file}: 대응 없음(키는 패키지 기준 vitest 파일 경로): ${testName}`);
			else if (typeof target === "string") {
				const known = tests.has(target) || [...tests].some((name) => target.endsWith(`::${name}`));
				if (!known) problems.push(`${name}: ${file}: Rust 시험 없음(형식: tests/<파일>.rs::<함수> 또는 <파일>::<함수>): ${target}`);
			} else if (target && typeof target.deferred === "string" && target.deferred.trim().length >= 10) {
				deferred.push(`${name}: ${file}: ${testName} → ${target.deferred}`);
			} else if (!target || typeof target.excluded !== "string" || target.excluded.trim().length < 10) {
				problems.push(`${name}: ${file}: 제외(excluded)나 보류(deferred) 이유가 없거나 너무 짧음: ${testName}`);
			}
		}
	}
	for (const [file, entries] of Object.entries(map)) {
		for (const testName of Object.keys(entries)) {
			if (!originals.get(file)?.has(testName)) problems.push(`${name}: ${file}: 원본에 없는 시험: ${testName}`);
		}
	}
}

if (problems.length > 0) {
	console.error(problems.join("\n"));
	console.error(`\n${problems.length} problem(s)`);
	process.exit(1);
}
if (deferred.length > 0 && process.argv.includes("--list-deferred")) console.log(deferred.join("\n"));
console.log(`test maps ok (${checked} original tests checked, ${deferred.length} deferred)`);
