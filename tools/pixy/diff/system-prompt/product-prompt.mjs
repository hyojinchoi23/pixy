import { reverseDefaultSections } from "../../rpc/product-prompt.mjs";
export { usesDefaultPreamble } from "../../rpc/product-prompt.mjs";

const defaultSections = /^([^\n]+)\n\n(<tools>\n[\s\S]*?\n<\/tools>)\n\n(<rules>\n[\s\S]*?\n<\/rules>)\n\n(<docs>\n[\s\S]*?\n<\/docs>)(?=\n\n|$)/;

export function reverseDefaultPrompt(prompt) {
	if (typeof prompt !== "string") return prompt;
	return prompt.replace(defaultSections, (_prefix, preamble, tools, rules, docs) => {
		const actual = reverseDefaultSections({ preamble, rules, docs });
		return [actual.preamble, tools, actual.rules, actual.docs].join("\n\n");
	});
}
