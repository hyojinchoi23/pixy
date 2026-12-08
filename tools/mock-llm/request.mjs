import { createHash } from "node:crypto";
import { originalName, productName } from "../pixy/identity/names.mjs";

const VOLATILE_KEYS = new Set(["prompt_cache_key", "metadata"]);
const PREAMBLE_PREFIX = "You are a coding assistant running ";
const PREAMBLE_SUFFIX = ", a coding agent harness. Help users inspect files, run commands, and modify code.";
const PREAMBLES = [productName, originalName].map(
	(name) => PREAMBLE_PREFIX + name("prompt.harness") + PREAMBLE_SUFFIX + "\n\n<tools>\n",
);
const DEFAULT_SECTIONS = /^([^\n]+)\n\n(<tools>\n[\s\S]*?\n<\/tools>)\n\n<rules>\n([\s\S]*?)\n<\/rules>\n\n<docs>\n([\s\S]*?)\n<\/docs>(?=\n\n<(?:addendum|project_context|skills|cwd)>\n|$)/;
const DOCS_TITLE_SUFFIX = " (read only when the user asks about the harness itself, its SDK, extensions, themes, skills, or TUI):";
const DOCS_READING_SUFFIX = " or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory";

function textSlots(owner, key, blockType) {
	const content = owner[key];
	if (typeof content === "string") return [{ owner, key }];
	if (!Array.isArray(content)) return [];
	return content
		.filter((block) => block?.type === blockType && typeof block.text === "string")
		.map((block) => ({ owner: block, key: "text" }));
}

function systemTextSlots(api, body) {
	if (api === "anthropic") return textSlots(body, "system", "text");

	const completions = api === "completions";
	const messages = completions ? body.messages : body.input;
	const slots = [];
	if (!completions && typeof body.instructions === "string") slots.push({ owner: body, key: "instructions" });
	if (!Array.isArray(messages)) return slots;
	for (const message of messages) {
		if (message?.role === "system" || message?.role === "developer") {
			slots.push(...textSlots(message, "content", completions ? "text" : "input_text"));
		}
	}
	return slots;
}

function restoreLine(lines, id, prefix, suffix, index) {
	const product = prefix + productName(id) + suffix;
	const original = prefix + originalName(id) + suffix;
	const matches = (line) => line === product || line === original;
	const at = lines.findIndex(matches);
	if (at === -1 || lines[at] !== product || at !== lines.findLastIndex(matches) || (index !== undefined && at !== index)) {
		throw new Error(`expected one Pixy default line for ${id}`);
	}
	lines[at] = original;
}

function restoreDefaultPrompt(api, body) {
	const slots = systemTextSlots(api, body).filter(({ owner, key }) =>
		PREAMBLES.some((preamble) => owner[key].startsWith(preamble)),
	);
	if (slots.length !== 1) throw new Error(`expected one default system prompt for ${api}, found ${slots.length}`);
	const [{ owner, key }] = slots;
	const text = owner[key];
	const sections = text.match(DEFAULT_SECTIONS);
	if (!sections) throw new Error(`missing generated sections in ${api} default system prompt`);
	const [leading, preamble, tools, rulesText, docsText] = sections;
	const intro = [preamble];
	const rules = rulesText.split("\n");
	const docs = docsText.split("\n");
	restoreLine(intro, "prompt.harness", PREAMBLE_PREFIX, PREAMBLE_SUFFIX, 0);
	restoreLine(rules, "prompt.sessionEnvironment", "- ", "");
	restoreLine(docs, "prompt.documentationTitle", "", DOCS_TITLE_SUFFIX, 0);
	restoreLine(docs, "prompt.documentationReading", "- When ", DOCS_READING_SUFFIX, 4);
	const restored = [intro[0], tools, `<rules>\n${rules.join("\n")}\n</rules>`, `<docs>\n${docs.join("\n")}\n</docs>`];
	owner[key] = restored.join("\n\n") + text.slice(leading.length);
}

function canonical(value, topLevel = true) {
	if (Array.isArray(value)) return value.map((item) => canonical(item, false));
	if (value && typeof value === "object") {
		const out = {};
		for (const key of Object.keys(value).sort()) {
			if (topLevel && VOLATILE_KEYS.has(key)) continue;
			out[key] = canonical(value[key], false);
		}
		return out;
	}
	return value;
}

function normalize(body) {
	let text = JSON.stringify(canonical(body));
	text = text.replace(
		/(^|[\s"(=]|\\[nrt])(?:[A-Za-z]:)?(?:(?:\/|\\\\)+[^/"\\:<>\r\n]+)*?(?:\/|\\\\)+packages(?:\/|\\\\)coding-agent(?:(\/|\\\\)|(?=\\[nrt]|[\s")<]|$))/g,
		(_, boundary, separator) => boundary + "<PKG>/packages/coding-agent" + (separator ? "/" : ""),
	);
	const cwds = new Set();
	for (const match of text.matchAll(/<cwd>\\n(.+?)\\n<\/cwd>/g)) cwds.add(match[1]);
	for (const cwd of [...cwds]) {
		if (cwd.startsWith("/private/")) cwds.add(cwd.slice("/private".length));
		else if (cwd.startsWith("/tmp/") || cwd.startsWith("/var/")) cwds.add(`/private${cwd}`);
	}
	for (const cwd of [...cwds].sort((a, b) => b.length - a.length)) text = text.split(cwd).join("<CWD>");
	return text;
}

const ENVIRONMENT_SECTION = /\n\n<environment>\nDate: \d{4}-\d{2}-\d{2} \(UTC[+-]\d{2}:\d{2}\)\n<\/environment>(?=\n\n<|$)/;
const PLATFORM_NOTE = /\nRuns on [^\n]*$/;

function removeEnvironmentSection(api, body) {
	for (const { owner, key } of systemTextSlots(api, body)) owner[key] = owner[key].replace(ENVIRONMENT_SECTION, "");
}

export function removePlatformNote(description) {
	return typeof description === "string" ? description.replace(PLATFORM_NOTE, "") : description;
}

function removeShellPlatformNotes(body) {
	for (const tool of Array.isArray(body.tools) ? body.tools : []) {
		const holder = tool?.function ?? tool;
		if (holder?.name === "bash" || holder?.name === "powershell") holder.description = removePlatformNote(holder.description);
	}
}

export function requestFingerprint(mode, api, scenario, body) {
	if (mode === "pixy" && scenario.pixyDefaultPrompt === true) {
		body = structuredClone(body);
		restoreDefaultPrompt(api, body);
		removeEnvironmentSection(api, body);
		removeShellPlatformNotes(body);
	}
	const normalized = normalize(body);
	const digest = createHash("sha256").update(normalized).digest("hex").slice(0, 12);
	return { normalized, digest };
}
