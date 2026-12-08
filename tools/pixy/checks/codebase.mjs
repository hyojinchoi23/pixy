#!/usr/bin/env node
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { checkPiNames } from "./pi-names.mjs";
import piNameBaseline from "./pi-name-baseline.json" with { type: "json" };
import piNameExceptions from "./pi-name-exceptions.json" with { type: "json" };

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
execFileSync(process.execPath, [join(root, "tools", "pixy", "identity", "generate.mjs"), "--check"], { stdio: "inherit" });
const cratesRoot = join(root, "crates");
const allow = JSON.parse(readFileSync(join(dirname(fileURLToPath(import.meta.url)), "allow.json"), "utf8"));

const ALLOWED_LINE_COMMENT = /^\s*\/\/\s*(INFALLIBLE|SAFETY):/;
const ALLOWED_SAFETY = /^\s*\/\/\s*SAFETY:/;
const SESSION_STATE_STATIC =
	/^\s*(pub(\([^)]*\))?\s+)?static\s+(mut\s+\w+|\w+\s*:\s*[^=;]*\b(Mutex|RwLock|RefCell|Cell|UnsafeCell|Atomic\w*)\b)/;
const UNSAFE_USE = /(?<![\w#])unsafe\b/;
const UNSAFE_NEEDS_SAFETY = /(?<![\w#])unsafe\s*(\{|impl\b|$)/;
const LINT_ESCAPE = /#!?\[\s*(allow|expect)\s*\([^\]]*clippy::disallowed_(methods|types)/;

function hasSafetyAbove(lines, index) {
	let start = index;
	while (start > 0 && /=\s*$/.test(lines[start - 1])) start--;
	for (let at = start - 1; at >= 0 && /^\s*\/\//.test(lines[at]); at--) {
		if (ALLOWED_SAFETY.test(lines[at])) return true;
	}
	return false;
}

function walk(dir, out = []) {
	if (!existsSync(dir)) return out;
	for (const name of readdirSync(dir)) {
		if (name === "target" || name === "node_modules" || name.startsWith(".")) continue;
		const path = join(dir, name);
		if (statSync(path).isDirectory()) walk(path, out);
		else out.push(path);
	}
	return out;
}

function rel(path) {
	return relative(root, path).split(sep).join("/");
}

function crateDirOf(file) {
	let dir = dirname(file);
	while (dir.startsWith(cratesRoot + sep)) {
		if (existsSync(join(dir, "Cargo.toml"))) return dir;
		dir = dirname(dir);
	}
	return undefined;
}

function isHandWritten(file) {
	if (!file.endsWith(".rs")) return false;
	const crateDir = crateDirOf(file);
	if (!crateDir) return false;
	const local = rel(file).slice(rel(crateDir).length + 1);
	return local.startsWith("src/") || local.startsWith("tests/");
}

const violations = [];
const unsafeReported = new Set();
const report = (file, line, rule, text) => violations.push(`${rel(file)}:${line}: [${rule}] ${text.trim()}`);

for (const { path, line, rule, symbol, token, problem, count } of checkPiNames(root, piNameBaseline, piNameExceptions)) {
	const occurrences = count ? ` (${count} occurrences)` : "";
	report(join(root, path), line, `Pi 이름 ${rule}`, `${problem}: ${symbol} ${JSON.stringify(token)}${occurrences}`);
}

const dispatchManifest = "tools/pixy/checks/dispatch/Cargo.toml";
const dispatchOffline = process.env.CI === "true" || process.env.GITHUB_ACTIONS === "true" ? [] : ["--offline"];
const dispatch = spawnSync("cargo", ["run", "--locked", ...dispatchOffline, "--release", "--manifest-path", dispatchManifest], {
	cwd: root,
	encoding: "utf8",
	stdio: ["ignore", "pipe", "inherit"],
});
if (!dispatch.error && [0, 1].includes(dispatch.status) && dispatch.stdout?.trim()) {
	for (const { path, line, rule, symbol, syntax, problem, count } of JSON.parse(dispatch.stdout)) {
		const occurrences = count > 1 ? ` (${count} occurrences)` : "";
		report(join(root, path), line, rule, `${problem} ${symbol} ${JSON.stringify(syntax)}${occurrences}`);
	}
} else {
	const detail = dispatch.error?.message ?? dispatch.signal ?? `exit ${dispatch.status}`;
	report(join(root, dispatchManifest), 1, "dispatch", `문자열 분기 검사 실행 실패 (${detail})`);
}

const crateFiles = walk(cratesRoot);
for (const file of crateFiles.filter(isHandWritten)) {
	const lines = readFileSync(file, "utf8").split(/\r?\n/);
	const path = rel(file);
	let inBlock = false;
	lines.forEach((text, index) => {
		const line = index + 1;
		if (inBlock) {
			if (text.includes("*/")) inBlock = false;
			return;
		}
		const code = text.replace(/\br(#+)"[\s\S]*?"\1/g, '""').replace(/"(?:[^"\\]|\\.)*"/g, '""');
		if (/\/\*(?![*!])/.test(code)) {
			report(file, line, "P8 주석", text);
			if (!code.includes("*/")) inBlock = true;
		}
		const lineComment = code.indexOf("//");
		if (lineComment >= 0) {
			const rest = code.slice(lineComment);
			const isDoc = rest.startsWith("///") || rest.startsWith("//!");
			if (!isDoc && !ALLOWED_LINE_COMMENT.test(rest)) report(file, line, "P8 주석", text);
		}
		if (UNSAFE_USE.test(code.slice(0, lineComment >= 0 ? lineComment : undefined))) {
			if (!allow.unsafeFiles.includes(path) && !unsafeReported.has(path)) {
				unsafeReported.add(path);
				report(file, line, "ADR-052 unsafe 파일", `${text.trim()} (allow.json unsafeFiles에 없는 파일)`);
			}
			if (UNSAFE_NEEDS_SAFETY.test(code.slice(0, lineComment >= 0 ? lineComment : undefined)) && !hasSafetyAbove(lines, index)) {
				report(file, line, "ADR-052 SAFETY", text);
			}
		}
		if (SESSION_STATE_STATIC.test(code) || /\bthread_local!\s*\{/.test(code)) {
			if (!allow.sharedStatics.includes(path)) report(file, line, "P1 전역 상태", text);
		}
		if (LINT_ESCAPE.test(code) && !allow.envAccess.includes(path)) report(file, line, "P2 우회", text);
	});
}

for (const file of crateFiles.filter((f) => f.endsWith("Cargo.toml"))) {
	const text = readFileSync(file, "utf8");
	if (/^\s*rquickjs\s*=/m.test(text) && !allow.quickjsCrates.includes(rel(dirname(file)))) {
		report(file, 1, "P6 엔진 경계", "rquickjs 의존은 엔진 crate에만 둔다");
	}
}

const publishExcluded = readFileSync(join(root, "tools", "pixy", "publish-exclude.txt"), "utf8")
	.split(/\r?\n/).map((line) => line.trim()).filter((line) => line && !line.startsWith("#"));
const isPublishExcluded = (path) => publishExcluded.some((entry) => path === entry || path.startsWith(`${entry}/`));
const RELATIVE_IMPORT = /(?:\bfrom\s*|\bimport\s*\(\s*|\bimport\s+)["'](\.{1,2}\/[^"']+)["']/g;

for (const file of walk(join(root, "tools")).filter((f) => /\.[cm]?js$/.test(f))) {
	const published = !isPublishExcluded(rel(file));
	readFileSync(file, "utf8").split(/\r?\n/).forEach((text, index) => {
		if (/\bimport\.meta\.main\b/.test(text)) {
			report(file, index + 1, "Node 버전 의존", "Node 24.2 미만에서 undefined인 진입점 판정이다. tools/pixy/is-main.mjs의 isMain(import.meta.url)을 쓴다");
		}
		if (!published) return;
		for (const [, specifier] of text.matchAll(RELATIVE_IMPORT)) {
			const target = rel(resolve(dirname(file), specifier));
			if (isPublishExcluded(target)) {
				report(file, index + 1, "공개 경계", `공개 트리에 없는 ${target}을 가져온다. 함께 쓰는 모듈은 publish-exclude.txt 밖에 둔다(ADR-041)`);
			}
		}
	});
}

{
	const versionOf = (manifest) => JSON.parse(execFileSync("cargo", ["metadata", "--offline", "--no-deps", "--format-version", "1", "--manifest-path", join(root, manifest)], { cwd: root, encoding: "utf8" })).packages.find((pkg) => pkg.manifest_path === join(root, manifest))?.version;
	const identityVersion = versionOf("crates/identity/Cargo.toml");
	const appVersion = versionOf("crates/app/Cargo.toml");
	if (!identityVersion || identityVersion !== appVersion) {
		report(join(root, "crates/app/Cargo.toml"), 1, "pixy-version", `pixy 버전(${appVersion})이 Pixy 버전 원천 crates/identity(${identityVersion})와 같아야 한다(ADR-075)`);
	}
}

const rootClippy = join(root, "clippy.toml");
if (!existsSync(rootClippy)) {
	report(rootClippy, 1, "clippy-config", "작업 공간의 금지 API 설정이 없다");
}

const inCi = process.env.CI === "true" || process.env.GITHUB_ACTIONS === "true";
if (!inCi) {
	const git = (...args) => execFileSync("git", args, { cwd: root, encoding: "utf8" }).trim();
	let hooksDir = "";
	let chosenDir = "";
	try {
		hooksDir = join(realpathSync.native(resolve(root, git("rev-parse", "--git-common-dir"))), "hooks");
		chosenDir = realpathSync.native(resolve(root, git("rev-parse", "--git-path", "hooks")));
	} catch {}
	const sourceDir = join(root, "tools", "pixy", "git-hooks");
	if (!hooksDir) {
		report(sourceDir, 1, "hook-sync", "git 저장소의 훅 경로를 알 수 없다");
	} else {
		if (chosenDir !== hooksDir) {
			report(sourceDir, 1, "hook-sync", `Git이 고르는 훅 경로(${chosenDir || "알 수 없음"})가 설치 경로(${hooksDir})가 아니다. bash tools/pixy/setup-repo.sh를 실행한다(ADR-054)`);
		}
		for (const hook of readdirSync(sourceDir)) {
			const installed = join(hooksDir, hook);
			const source = join(sourceDir, hook);
			if (!existsSync(installed)) {
				report(source, 1, "hook-sync", `git 훅이 설치되어 있지 않다(${installed}). bash tools/pixy/setup-repo.sh를 실행한다(ADR-054)`);
			} else if (readFileSync(installed, "utf8") !== readFileSync(source, "utf8")) {
				report(source, 1, "hook-sync", "설치된 git 훅이 원본과 다르다. bash tools/pixy/setup-repo.sh를 다시 실행한다(ADR-049)");
			} else if ((statSync(installed).mode & 0o111) === 0) {
				report(source, 1, "hook-sync", "설치된 git 훅에 실행 권한이 없다. bash tools/pixy/setup-repo.sh를 다시 실행한다(ADR-049)");
			}
		}
	}
}

if (violations.length > 0) {
	console.error(violations.join("\n"));
	console.error(`\n${violations.length} violation(s). 규칙: AGENTS.md, 예외·기준 목록: tools/pixy/checks/{allow,pi-name-exceptions,pi-name-baseline,dispatch-baseline}.json`);
	process.exit(1);
}
const tests = ["tools/pixy/app-replay/*.test.mjs"];
if (existsSync(join(root, "tools", "pixy", "cache"))) tests.unshift("tools/pixy/cache/*.test.mjs");
if (process.platform === "win32") {
	console.log("Skipping E5/E2 harness tests on Windows.");
} else {
	tests.unshift("tools/pixy/process-tree.test.mjs");
	if (existsSync(join(root, "tools", "pixy", "e5"))) tests.unshift("tools/pixy/e5/*.test.mjs");
}
execFileSync(process.execPath, ["--test", ...tests], { cwd: root, stdio: "inherit" });
console.log("codebase checks passed");
