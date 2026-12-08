import { removePlatformNote } from "../../mock-llm/request.mjs";
import { reverseDefaultSections } from "./product-prompt.mjs";

function reverseToolsAdded(message) {
	if (!Array.isArray(message?.toolsAdded)) return message;
	return {
		...message,
		toolsAdded: message.toolsAdded.map((tool) => (
			tool?.name === "bash" || tool?.name === "powershell" ? { ...tool, description: removePlatformNote(tool.description) } : tool
		)),
	};
}

function reverseSystemMessage(original) {
	const message = reverseToolsAdded(original);
	const sections = message?.sections;
	if (message?.role !== "system" || !sections || typeof sections !== "object" || Array.isArray(sections)) return message;
	const comparison = { ...reverseDefaultSections(sections) };
	if (typeof comparison.environment === "string"
		&& /^<environment>\nDate: \d{4}-\d{2}-\d{2} \(UTC[+-]\d{2}:\d{2}\)\n<\/environment>$/.test(comparison.environment)) {
		delete comparison.environment;
	}
	return { ...message, sections: comparison };
}

export function reverseRpcRecord(record) {
	if (record.k === "file") {
		return { ...record, lines: record.lines.map((line) => (
			line?.type === "message" ? { ...line, message: reverseSystemMessage(line.message) } : line
		)) };
	}
	if (record.k !== "out") return record;
	const value = record.value;
	if (value?.type === "message_start" || value?.type === "message_end") {
		return { ...record, value: { ...value, message: reverseSystemMessage(value.message) } };
	}
	if (value?.type === "agent_end" && Array.isArray(value.messages)) {
		return { ...record, value: { ...value, messages: value.messages.map(reverseSystemMessage) } };
	}
	if (value?.type === "response" && value.command === "get_messages" && value.success === true && Array.isArray(value.data?.messages)) {
		return { ...record, value: { ...value, data: { ...value.data, messages: value.data.messages.map(reverseSystemMessage) } } };
	}
	return record;
}
