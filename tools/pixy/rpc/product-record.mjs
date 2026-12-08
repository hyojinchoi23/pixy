import { reverseDefaultSections } from "../diff/system-prompt/product-prompt.mjs";

function reverseSystemMessage(message) {
	const sections = message?.sections;
	if (message?.role !== "system" || !sections || typeof sections !== "object" || Array.isArray(sections)) return message;
	return { ...message, sections: reverseDefaultSections(sections) };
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
