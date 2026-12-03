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

function cargoTests(cargoArgs) {
	const out = execFileSync("cargo", ["test", ...cargoArgs, "--no-run", "--message-format=json"], {
		cwd: root,
		encoding: "utf8",
		stdio: ["ignore", "pipe", "inherit"],
		maxBuffer: 256 * 1024 * 1024,
	});
	const listed = new Map();
	for (const line of out.split("\n")) {
		if (!line.startsWith("{")) continue;
		const message = JSON.parse(line);
		if (message.reason !== "compiler-artifact" || !message.profile?.test || !message.executable) continue;
		const integration = message.target.kind.includes("test");
		const binary = integration ? message.target.name : "lib";
		const names = execFileSync(message.executable, ["--list", "--format", "terse"], { cwd: root, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 })
			.split("\n")
			.filter((entry) => entry.endsWith(": test"))
			.map((entry) => entry.slice(0, -": test".length));
		listed.set(message.executable, { integration, binary, source: message.target.src_path, names: new Set(names) });
	}
	return [...listed.values()];
}

function inOrder(wanted, name) {
	const segments = name.split("::");
	let from = 0;
	for (const part of wanted) {
		const at = segments.indexOf(part, from);
		if (at < 0) return false;
		from = at + 1;
	}
	return segments[segments.length - 1] === wanted[wanted.length - 1];
}

function cargoHas(binaries, target) {
	const at = target.lastIndexOf("::");
	const path = target.slice(0, at);
	const fn = target.slice(at + 2);
	const moduleOf = (file) => file.replace(/\.rs$/, "").split("/").filter((part, index, all) => !(part === "mod" && index === all.length - 1));
	const anyBinary = (wanted) => binaries.some((b) => [...b.names].some((name) => inOrder(wanted, name)));
	if (path.startsWith("tests/")) {
		const parts = moduleOf(path.slice("tests/".length));
		const wanted = [...parts.slice(1), fn];
		if (binaries.some((b) => b.integration && b.binary === parts[0] && [...b.names].some((name) => inOrder(wanted, name)))) return true;
		return anyBinary([...parts, fn].filter((part, index) => index > 0));
	}
	if (path.startsWith("src/")) return anyBinary([...moduleOf(path.slice("src/".length)), fn]);
	const parts = path.split("::");
	if (binaries.some((b) => b.integration && b.binary === parts[0] && [...b.names].some((name) => inOrder([...parts.slice(1), fn], name)))) return true;
	return anyBinary([...parts, fn]);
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

// `$platforms`: 조건은 설명 문자열(환경 변수 등) 또는 OS 이름 목록이다. 환경 조건(OS·환경 변수)으로 vitest가 열거하지 않을 수 있는 시험 파일 → 조건 설명.
// 조건만 보고 정하지 않고, 이 환경에서 vitest가 그 파일의 시험을 실제로 열거했는지로 판정한다.
// 열거된 파일은 평소대로 원본 시험명을 전부 대조하고, 열거되지 않은 파일만 이름 대조(누락·잉여)를 건너뛴다.
function takeUnlistedFiles(name, map, scope, originals, problems) {
	const conditions = map.$platforms ?? {};
	delete map.$platforms;
	const unlisted = new Set();
	for (const [file, condition] of Object.entries(conditions)) {
		if (!(Array.isArray(condition) ? condition.length > 0 && condition.every((entry) => typeof entry === "string" && entry.trim()) : typeof condition === "string" && condition.trim().length >= 5)) problems.push(`${name}: $platforms의 조건 설명이 없거나 너무 짧음: ${file}`);
		if (!scope?.has(file)) problems.push(`${name}: $platforms의 파일이 $scope에 없음: ${file}`);
		else if ((originals.get(file)?.size ?? 0) === 0) unlisted.add(file);
	}
	for (const file of unlisted) originals.delete(file);
	return unlisted;
}

const args = process.argv.slice(2);
const useCargo = args.includes("--cargo");
const cargoOnly = args.flatMap((arg, index) => (arg === "--crate" ? [args[index + 1]] : []));

const problems = [];
const deferred = [];
let checked = 0;
let cargoChecked = 0;
let workspaceBinaries;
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
	const unlisted = takeUnlistedFiles(name, map, scope, originals, problems);
	if (scope) {
		for (const file of scope) if (!originals.has(file) && !unlisted.has(file)) problems.push(`${name}: $scope의 시험 파일이 원본에 없음: ${file}`);
	}
	const tests = rustTests(crateDir);
	let cargoBinaries;
	if (useCargo && (cargoOnly.length === 0 || cargoOnly.includes(name))) {
		if (cargoOnly.length === 0) workspaceBinaries ??= cargoTests(["--workspace"]);
		cargoBinaries = (cargoOnly.length === 0 ? workspaceBinaries : cargoTests(["-p", name])).filter((b) => b.source.startsWith(join(crateDir, sep)));
	}
	const checkTarget = (file, testName, target) => {
		checked++;
		if (target === undefined) problems.push(`${name}: ${file}: 대응 없음(키는 패키지 기준 vitest 파일 경로): ${testName}`);
		else if (typeof target === "string") {
			const known = tests.has(target) || [...tests].some((name) => target.endsWith(`::${name}`));
			if (known && cargoBinaries) {
				cargoChecked++;
				if (!cargoHas(cargoBinaries, target)) problems.push(`${name}: ${file}: Cargo가 실행하는 시험 목록에 없음(#[cfg]로 빠졌거나 mod로 이어지지 않음): ${target}`);
			}
			if (!known) problems.push(`${name}: ${file}: Rust 시험 없음(형식: tests/<파일>.rs::<함수> 또는 <파일>::<함수>): ${target}`);
		} else if (target && typeof target.deferred === "string" && target.deferred.trim().length >= 10) {
			deferred.push(`${name}: ${file}: ${testName} → ${target.deferred}`);
		} else if (!target || typeof target.excluded !== "string" || target.excluded.trim().length < 10) {
			problems.push(`${name}: ${file}: 제외(excluded)나 보류(deferred) 이유가 없거나 너무 짧음: ${testName}`);
		}
	};
	for (const [file, names] of originals) {
		const entries = map[file] ?? {};
		for (const testName of names) checkTarget(file, testName, entries[testName]);
	}
	for (const file of unlisted) {
		for (const [testName, target] of Object.entries(map[file] ?? {})) checkTarget(file, testName, target);
	}
	for (const [file, entries] of Object.entries(map)) {
		if (unlisted.has(file)) continue;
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
console.log(`test maps ok (${checked} original tests checked, ${deferred.length} deferred${useCargo ? `, ${cargoChecked} confirmed in cargo test --list` : ""})`);
