import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, extname, join, relative, resolve, sep } from "node:path";
import table from "../identity/names.json" with { type: "json" };
import { nameKind, originalName, productName } from "../identity/names.mjs";
import { isPackageDoc, mapPackageDoc, packageDocNameMatches } from "../package-docs.mjs";
import { isMain } from "../is-main.mjs";

const quote = RegExp.escape;
const repoPath = (root, file) => relative(root, file).split(sep).join("/");
const oldEnvPattern = originalName("env.productKeyPattern");
const oldPrefix = oldEnvPattern.slice(0, -1);
const newPrefix = productName("app.environmentPrefix") + "_";
const oldEnvKey = new RegExp(`^${oldPrefix}(?:[A-Z][A-Z0-9_]*|\\*)$`);
const newEnvKey = new RegExp(`^${newPrefix}[A-Z][A-Z0-9_]*$`);
const oldPackage = originalName("app.packageName");
const oldExecutable = originalName("app.fallbackExecutable");
const oldDir = originalName("app.fallbackConfigDir");
const oldHost = new URL(originalName("provider.attributionUrl")).hostname;
const bridgePrefix = originalName("extension.bridge.prefix");
const versionPrefix = originalName("provider.userAgentVersionPrefix");
const packageScope = oldPackage.split("/")[0];
const agentEnv = originalName("env.aiAgent");

const renamed = table.filter(({ original, product, kind }) => kind === "external" || original !== product);
const currentNames = new Set(table.filter(({ kind }) => kind !== "external").map(({ product }) => product));
const legacyNames = renamed.filter(({ original, kind }) => kind === "external" || !currentNames.has(original));
const identifiers = new Set(legacyNames.filter(({ kind }) =>
	kind === "identifier" || kind === "configKey",
).map(({ original }) => original));
const shortNames = new Set(renamed.map(({ original }) => original).filter((name) => /^\p{L}{1,2}$/u.test(name)));
const exactStrings = legacyNames
	.filter(({ kind, original }) => kind !== "url" && !shortNames.has(original) &&
		original !== oldDir && original !== oldEnvPattern && original !== versionPrefix && !original.startsWith(bridgePrefix) &&
		!/[\x00-\x1f]/.test(original) && !oldEnvKey.test(original) && original !== oldPackage)
	.map(({ original }) => original);
const assetKeys = ["pi-url-params", "pi-share-base-url", "pi-share:v1:sidebar-width"];
const textNames = [...new Set([...exactStrings, ...assetKeys])].sort((a, b) => b.length - a.length);
const markerPattern = new RegExp(renamed.filter(({ kind }) => kind === "marker")
	.map(({ original }) => quote(original)).join("|"), "g");
const literalPattern = new RegExp([
	String.raw`(?<url>(?:git\+)?https?://(?:[a-z0-9-]+\.)*${quote(oldHost)}(?=$|[/:?#\s"'<>),\x60\]}])(?:[/:?#][^\s"'<>),\x60\]}]*)?)`,
	String.raw`(?<repository>(?:git\+)?https://github\.com/${quote(packageScope.slice(1))}/${quote(oldExecutable)}(?:\.git|/releases/[^\s"'<>),]+)(?![\w-]))`,
	String.raw`(?<package>(?<![\w@.-])(?:${quote(packageScope)}|@mariozechner|\{scope\})/${quote(oldExecutable)}-[a-z][a-z0-9-]*)`,
	String.raw`(?<path>(?<![\w.])${quote(oldDir)}(?=$|[/\\\s"'\x60,;)\]}]|\.$))`,
	String.raw`(?<env>(?:(?<!\w)|(?<=\\[nrt]))${oldPrefix}(?:[A-Z][A-Z0-9_]*|\*)(?![\w-]))`,
	String.raw`(?<bridge>(?<![\w./\\-])${quote(bridgePrefix)}(?:[a-zA-Z][\w-]*(?:\.[a-zA-Z][\w-]*)*)?(?![\w/-]))`,
	String.raw`(?<version>(?<![\w./\\-])${quote(versionPrefix)}(?=$|[\d{%]))`,
	String.raw`(?<name>(?<![\w@/\\-])(?:${textNames.map(quote).join("|")})(?![\w-]))`,
].join("|"), "g");
const rustString = /\b(?:br|cr|r)(?<hash>#*)"[\s\S]*?"\k<hash>|(?:\b[bc])?"(?:[^"\\]|\\[\s\S])*"/;
const quoted = /"(?:[^"\\]|\\[\s\S])*"|'(?:[^'\\]|\\[\s\S])*'|`(?:[^`\\]|\\[\s\S])*`/;
const comment = /\/\/[^\n]*|\/\*[\s\S]*?\*\//;
const rustChar = /b?'(?:[^'\\\n]|\\(?:x[\da-fA-F]{2}|u\{[\da-fA-F_]+\}|.))'/;
const lex = {
	rust: new RegExp(String.raw`(?<comment>${comment.source})|(?<string>${rustString.source})|(?<char>${rustChar.source})|(?<id>[\p{L}_][\p{L}\p{N}_]*)|[^\s]`, "gu"),
	script: new RegExp(String.raw`(?<comment>${comment.source})|(?<string>${quoted.source})|(?<id>[$\p{L}_][$\p{L}\p{N}_]*)|[^\s]`, "gu"),
	json: new RegExp(String.raw`(?<string>${quoted.source})|(?<id>[a-z]+)|[^\s]`, "g"),
};
const productSourcePath = /^(?:crates\/[^/]+|rust\/app)\/src\//;
const prosePi = /(?<![\p{L}\p{M}\p{N}_])Pi(?![\p{L}\p{M}\p{N}_])/gu;
const identifierBoundary = /[_$]+|(?<=[\p{Ll}\p{N}])(?=\p{Lu})|(?<=\p{Lu})(?=\p{Lu}\p{Ll})/u;

function bodyOf(raw) {
	const rustRaw = /^(?:br|cr|r)(#*)"/.exec(raw);
	if (rustRaw) return [raw.slice(rustRaw[0].length, -1 - rustRaw[1].length), rustRaw[0].length];
	const start = /^(?:b|c)"/.test(raw) ? 2 : 1;
	return [raw.slice(start, -1), start];
}

function scanLiteral(value, emit) {
	const marker = value.replace(/\\(?:x(1[bB]|07)|u\{0*(1[bB]|7)\}|u00(1[bB]|07))/g,
		(_, hex, rust, js) => String.fromCharCode(parseInt(hex || rust || js, 16)));
	for (const match of marker.matchAll(markerPattern)) emit("name", match[0], match.index);
	for (const match of value.matchAll(literalPattern)) {
		const { env, path, bridge, url, repository, package: specifier } = match.groups;
		let token = match[0];
		const after = value.slice(match.index + token.length);
		if (bridge === bridgePrefix && after && !/^\$?\{/.test(after)) continue;
		if (bridge && /^\.(?:\$?\{|$)/.test(after)) token += ".";
		const rule = env && !identifiers.has(token) ? "env-key" : path ? "path" : url || repository ? "url" : specifier ? "package" : "name";
		emit(rule, token, match.index);
	}
}

function rustImpl(tokens, start) {
	let level = 0;
	let first;
	let target;
	let afterFor = false;
	for (let i = start; i < tokens.length; i++) {
		const { 0: value, groups } = tokens[i];
		if (value === "<") level++;
		if (value === ">") level--;
		if (level !== 0) continue;
		if (value === "{" || value === "where" || value === ";") break;
		if (value === "for") afterFor = true;
		else if (afterFor) target ??= groups.id;
		else first ??= groups.id;
	}
	return target ? `${first} for ${target}` : first;
}

function declaration(tokens, index, language, pending) {
	const at = (offset) => tokens[index + offset]?.[0];
	const word = at(0);
	if (language === "json") {
		return at(1) === ":" && tokens[index].groups.string ? bodyOf(word)[0] : undefined;
	}
	if (language === "rust") {
		if (pending || (word === "const" && at(-1) === "*")) return;
		if (word === "impl" && !["->", ":", ">", ",", "(", "="].includes(at(-1))) {
			return rustImpl(tokens, index + 1);
		}
	}
	const keywords = language === "rust" ? /^(fn|mod|struct|enum|union|trait|type|const|static)$/ : /^(function|class|const|let|var)$/;
	if (!keywords.test(word)) return;
	const nameIndex = word === "static" && at(1) === "mut" ? 2 : word === "function" && at(1) === "*" ? 2 : 1;
	return tokens[index + nameIndex]?.groups.id;
}

function readMarkup(path, source, emit, include) {
	const tags = /<!--[\s\S]*?-->|<([a-z][\w:-]*)\b(?:"[^"]*"|'[^']*'|[^'">])*?>/gi;
	const scriptEnd = /<\/script\s*>/gi;
	let end = 0;
	for (let tag; (tag = tags.exec(source));) {
		scanLiteral(source.slice(end, tag.index), (rule, token, at) => emit(rule, "<text>", token, end + at));
		end = tags.lastIndex;
		if (!tag[1]) continue;
		scanLiteral(tag[0], (rule, token, at) => emit(rule, tag[1], token, tag.index + at));
		for (const attr of tag[0].matchAll(/\b(name|id|value|content)\s*=\s*(?:(["'])(.*?)\2|([^\s>]+))/g)) {
			const value = attr[3] ?? attr[4];
			if (shortNames.has(value)) emit("name", `${tag[1]}[${attr[1]}]`, value, tag.index + attr.index);
		}
		if (tag[1].toLowerCase() !== "script") continue;
		scriptEnd.lastIndex = end;
		const close = scriptEnd.exec(source);
		if (!close) continue;
		readSource(`${path}.js`, source.slice(end, close.index),
			(rule, symbol, token, at) => emit(rule, symbol, token, end + at), include);
		end = tags.lastIndex = scriptEnd.lastIndex;
	}
	scanLiteral(source.slice(end), (rule, token, at) => emit(rule, "<text>", token, end + at));
}

function readSource(path, source, emit, include) {
	const suffix = extname(path);
	const language = suffix === ".rs" ? "rust" : suffix === ".json" ? "json" : /\.[cm]?[jt]sx?$/.test(suffix) ? "script" : undefined;
	if (!language) {
		if (suffix === ".html" || suffix === ".svg") {
			readMarkup(path, source, emit, include);
		} else {
			scanLiteral(source, (rule, token, at) => emit(rule, "<text>", token, at));
			if (suffix === ".sh") {
				const shellValue = new RegExp(String.raw`(?:^\s*(?:exec\s+)?|\b${quote(agentEnv)}\s*=\s*["']?)(${quote(oldExecutable)})(?=$|[\s"';])`, "gm");
				for (const match of source.matchAll(shellValue)) {
					emit("name", "<shell>", match[1], match.index + match[0].lastIndexOf(match[1]));
				}
			}
		}
		return;
	}

	const tokens = [...source.matchAll(lex[language])];
	const productSource = productSourcePath.test(path);
	const scopes = [{ names: [], pending: undefined }];
	for (let i = 0; i < tokens.length; i++) {
		const { 0: value, groups, index } = tokens[i];
		const at = (offset) => tokens[i + offset]?.[0];
		const scope = scopes.at(-1);
		const name = declaration(tokens, i, language, scope.pending);
		if (name) scope.pending = name;
		const symbol = [...scope.names, scope.pending].filter(Boolean).join("::") || "<module>";
		if (groups.string) {
			const [body, offset] = bodyOf(value);
			const report = (rule, token, at = 0) => emit(rule, symbol, token, index + offset + at);
			const greekPi = { pi: "π", Pi: "Π" }[body];
			const math = greekPi && at(1) === "=" && at(2) === ">" && tokens[i + 3]?.groups.string
				&& bodyOf(at(3))[0] === greekPi;
			if (shortNames.has(body) && !math && (body !== "π" || /(?:brand|app_?name|display_?name|^name$)/i.test(symbol))) {
				report("name", body);
			} else {
				scanLiteral(body, report);
				if (productSource && !math) {
					const prose = /^(?:br|cr|r)#*"/.test(value) ? body : body.replace(/(\\\\)|\\[nrt]/g, (_, backslash) => backslash ?? "  ");
					for (const match of prose.matchAll(prosePi)) report("name", match[0], match.index);
				}
			}
			if (newEnvKey.test(body) &&
				(/^(?:env|env_value|var|var_os|lookup)$/.test(at(-2)) ||
					(at(-2) === "get" && /^(?:env|environment)$/.test(at(-4))) ||
					(at(-2) === "env" && at(-1) === "[") ||
					(at(-2) === "!" && /^(?:option_)?env$/.test(at(-3))))) {
				report("env-access", body);
			}
			if (language === "rust" && at(-3)?.match(/^include_(str|bytes)$/) && at(-2) === "!" && at(-1) === "(") {
				include(body);
			}
		} else if (groups.id) {
			const knownIdentifier = identifiers.has(value) && (!shortNames.has(value) ||
				(value === oldExecutable && isExtensionBinding(path, language, at)));
			const legacyFragment = productSource && value !== oldExecutable &&
				value.split(identifierBoundary).some((part) => /^(?:Pi|pi)$/.test(part));
			if (language !== "json" && (knownIdentifier || legacyFragment)) {
				emit("identifier", symbol, value, index);
			} else if (oldEnvKey.test(value)) {
				emit("env-key", symbol, value, index);
			} else if (newEnvKey.test(value) && at(-1) === "." && at(-2) === "env" && at(-4) === "process") {
				emit("env-access", symbol, value, index);
			}
		} else if (groups.comment?.startsWith("///") || groups.comment?.startsWith("//!")) {
			scanLiteral(value, (rule, token, at) => emit(rule, symbol, token, index + at));
		}

		if (value === "{" || (language === "json" && value === "[")) {
			scopes.push({ names: scope.pending ? [...scope.names, scope.pending] : scope.names, pending: undefined });
			scope.pending = undefined;
		} else if (value === "}" || (language === "json" && value === "]")) {
			if (scopes.length > 1) scopes.pop();
		} else if (value === ";" || (language === "json" && value === ",")) {
			scope.pending = undefined;
		}
	}
}

const identifiersForBinding = new Set(table.filter(({ kind, original }) =>
	kind === "bridgeTag" && original.startsWith(bridgePrefix),
).map(({ original }) => original.split(".")[1]).filter(Boolean));

function isExtensionBinding(path, language, at) {
	if (language === "rust") {
		if (basename(path) === `${originalName("extension.manifestModule")}.rs`) return true;
		if (at(1) === ":" && (at(2) === "ExtensionAPI" || (at(2) === "&" && at(3) === "ExtensionAPI"))) return true;
		if (at(-2) === "self" && at(-1) === ".") return true;
		return /\/extensions\//.test(path) && (at(-1) === "&" || at(1) === "," ||
			(at(1) === "." && /^(?:register_\w+|get_\w+|set_\w+|clone|env)$/.test(at(2))));
	}
	if (at(1) === "." && identifiersForBinding.has(at(2))) return true;
	return /\/(?:extensions|examples)\//.test(path) && at(-1) === "(" &&
		(at(-3) === "function" || at(-2) === "function");
}

export function scanPiNames(path, source, include = () => {}) {
	const findings = [];
	const emit = (rule, symbol, token, offset = 0) => {
		const line = source.slice(0, offset).split("\n").length;
		findings.push({ rule, path, symbol, token, line });
	};
	const name = basename(path);
	const stem = basename(path, extname(path));
	if (identifiers.has(stem) || stem === oldExecutable) emit("filename", "<filename>", name);
	else scanLiteral(name, (rule, token) => emit("filename", "<filename>", token));
	readSource(path, source, emit, include);
	return findings;
}

function filesUnder(dir) {
	if (!existsSync(dir)) return [];
	return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
		const file = join(dir, entry.name);
		if (entry.isDirectory()) return filesUnder(file);
		return entry.isFile() ? [file] : [];
	});
}

function scanPackageOutput(output) {
	return filesUnder(output).flatMap((file) => {
		const path = repoPath(output, file);
		const packagedPath = `package/${path}`;
		const data = readFileSync(file);
		const source = data.includes(0) ? "" : data.toString("utf8");
		if (!isPackageDoc(path)) return scanPiNames(packagedPath, source);

		const text = mapPackageDoc(path, source, (chunk) => chunk, (chunk) => chunk.replace(/[^\r\n]/g, " "));
		const findings = scanPiNames(packagedPath, text).filter(({ rule }) => rule !== "env-access");
		const reported = new Set(findings.map(({ line, token }) => JSON.stringify([line, token])));
		for (const { 0: token, index } of packageDocNameMatches(text)) {
			const line = text.slice(0, index).split("\n").length;
			if (!reported.has(JSON.stringify([line, token]))) {
				findings.push({ rule: "name", path: packagedPath, symbol: "<text>", token, line });
			}
		}
		return findings;
	});
}

export function scanPackage(root) {
	const staging = mkdtempSync(join(root, ".pi-name-package-"));
	try {
		const input = join(staging, "stub");
		const output = join(staging, "output");
		writeFileSync(input, "");
		execFileSync("bash", [
			"tools/pixy/package.sh", repoPath(root, input), repoPath(root, output),
		], { cwd: root, stdio: ["ignore", "pipe", "inherit"] });
		return scanPackageOutput(output);
	} finally {
		rmSync(staging, { recursive: true, force: true });
	}
}

if (isMain(import.meta.url)) {
	const [output] = process.argv.slice(2);
	const root = resolve(import.meta.dirname, "../../..");
	if (output) readFileSync(join(output, "package.json"));
	const findings = output ? scanPackageOutput(output) : scanPackage(root);
	for (const { path, line, rule, token } of findings) {
		console.error(`${path}:${line}: [${rule}] ${JSON.stringify(token)}`);
	}
	if (findings.length) process.exitCode = 1;
	else console.log("Package name check passed");
}

export function scanSources(root) {
	const crates = join(root, "crates");
	const srcRoots = existsSync(crates)
		? readdirSync(crates, { withFileTypes: true }).filter((entry) => entry.isDirectory()).map(({ name }) => join(crates, name, "src"))
		: [];
	srcRoots.push(join(root, "rust", "app", "src"));
	const files = srcRoots.flatMap(filesUnder);
	const checked = new Set(files);
	const embedded = new Set();
	const scan = (file, path) => {
		const data = readFileSync(file);
		return scanPiNames(path, data.includes(0) ? "" : data.toString("utf8"), (asset) => {
			const target = resolve(dirname(file), asset);
			if (repoPath(root, target).startsWith("packages/") && !checked.has(target) && existsSync(target)) {
				embedded.add(target);
			}
		});
	};
	const findings = files.flatMap((file) => scan(file, repoPath(root, file)));
	for (const file of embedded) findings.push(...scan(file, `embedded/${repoPath(root, file)}`));
	return findings;
}

const locationKey = ({ rule, path, symbol, token }) => JSON.stringify([rule, path, symbol, token]);

export function compareFindings(findings, baseline, exceptions) {
	const remaining = new Map();
	for (const [entries, label] of [[baseline, "baseline"], [exceptions, "exception"]]) {
		for (const entry of entries) {
			const key = locationKey(entry);
			if (remaining.has(key)) throw new Error(`duplicate Pi name entry: ${key}`);
			if ([entry.rule, entry.path, entry.symbol, entry.token].some((value) => typeof value !== "string" || value.length === 0) ||
				!Number.isSafeInteger(entry.count) || entry.count < 1) throw new Error(`invalid Pi name entry: ${key}`);
			if (label === "exception") {
				if (entry.id !== "catalog.baseUrl" && nameKind(entry.id) !== "external") throw new Error(`expected external identity: ${entry.id}`);
				if (originalName(entry.id) !== entry.token || !entry.evidence?.trim()) throw new Error(`missing evidence or exact token: ${key}`);
			}
			remaining.set(key, { ...entry, label });
		}
	}
	const problems = [];
	for (const hit of findings) {
		const entry = remaining.get(locationKey(hit));
		if (entry?.count > 0) entry.count--;
		else problems.push({ ...hit, problem: "unexpected" });
	}
	for (const { label, ...entry } of remaining.values()) {
		if (entry.count > 0) problems.push({ ...entry, line: 1, problem: `unused ${label}` });
	}
	return problems;
}

export function checkPiNames(root, baseline, exceptions) {
	return compareFindings([...scanSources(root), ...scanPackage(root)], baseline, exceptions);
}
