import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { originalName, productName } from "../../identity/names.mjs";

const defaultSections = /^([^\n]+)\n\n(<tools>\n[\s\S]*?\n<\/tools>)\n\n(<rules>\n[\s\S]*?\n<\/rules>)\n\n(<docs>\n[\s\S]*?\n<\/docs>)(?=\n\n|$)/;
const preambleLine = (name) => `You are a coding assistant running ${name}, a coding agent harness. Help users inspect files, run commands, and modify code.`;
const ruleLine = (name) => `- ${name}`;
const titleLine = (name) => `${name} (read only when the user asks about the harness itself, its SDK, extensions, themes, skills, or TUI):`;
const readingLine = (name) => `- When ${name} or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory`;
const preambleId = "prompt.harness";

function reverseLine(line, id, render) {
	const original = render(originalName(id));
	if (line === original) throw new Error(`expected Pixy default line for ${id}`);
	return line === render(productName(id)) ? original : line;
}

function reverseRules(rules) {
	const lines = rules.split("\n");
	const id = "prompt.sessionEnvironment";
	const productRule = ruleLine(productName(id));
	const originalRule = ruleLine(originalName(id));
	if (lines.includes(originalRule)) throw new Error(`expected Pixy default line for ${id}`);
	const index = lines.indexOf(productRule);
	if (index > 0 && index < lines.length - 1 && index === lines.lastIndexOf(productRule)) {
		lines[index] = originalRule;
	}
	return lines.join("\n");
}

function reverseDocs(docs) {
	const lines = docs.split("\n");
	if (lines.length > 5) {
		lines[1] = reverseLine(lines[1], "prompt.documentationTitle", titleLine);
		lines[5] = reverseLine(lines[5], "prompt.documentationReading", readingLine);
	}
	return lines.join("\n");
}

export function reverseDefaultSections(sections) {
	const { preamble, rules, docs } = sections;
	if (typeof preamble === "string" && preamble !== preambleLine(originalName(preambleId))
		&& preamble !== preambleLine(productName(preambleId))) return sections;
	const actual = { ...sections };
	if (typeof preamble === "string") actual.preamble = reverseLine(preamble, preambleId, preambleLine);
	if (typeof rules === "string" && rules.startsWith("<rules>\n") && rules.endsWith("\n</rules>")) actual.rules = reverseRules(rules);
	if (typeof docs === "string" && docs.startsWith("<docs>\n") && docs.endsWith("\n</docs>")) actual.docs = reverseDocs(docs);
	return actual;
}

export function reverseDefaultPrompt(prompt) {
	if (typeof prompt !== "string") return prompt;
	return prompt.replace(defaultSections, (_prefix, preamble, tools, rules, docs) => {
		const actual = reverseDefaultSections({ preamble, rules, docs });
		return [actual.preamble, tools, actual.rules, actual.docs].join("\n\n");
	});
}

export function usesDefaultPreamble(work, agentDir) {
	const path = [join(work, productName("app.configDir"), "SYSTEM.md"), join(agentDir, "SYSTEM.md")].find(existsSync);
	return path === undefined || readFileSync(path, "utf8").replace(/^\uFEFF/, "") === "";
}
