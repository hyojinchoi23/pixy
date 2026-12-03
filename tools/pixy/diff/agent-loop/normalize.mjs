import { normalizeRun as normalizeAiRun } from "../ai-stream/normalize.mjs";

export function normalizeRun(run) {
	const { events, result, error } = normalizeAiRun({
		requests: [],
		events: run.trace,
		result: run.messages,
		error: run.error,
	});
	return { trace: events, messages: result, error };
}
