const DROPPED_HEADERS = /^(user-agent|x-stainless-.*|x-goog-api-client|content-length|accept-encoding|connection|host|x-amz-user-agent|proxy-connection)$/i;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const ISO_TIME = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})$/;

export function normalizeRun(run) {
	const ids = new Map();
	const idFor = (value) => {
		if (!ids.has(value)) ids.set(value, `id#${ids.size + 1}`);
		return ids.get(value);
	};
	const walk = (value, key) => {
		if (Array.isArray(value)) return value.map((item) => walk(item));
		if (value && typeof value === "object") {
			const out = {};
			for (const [k, v] of Object.entries(value)) out[k] = walk(v, k);
			return out;
		}
		if (typeof value === "number" && key === "timestamp" && value > 1e9) return "<EPOCH>";
		if (typeof value === "number" && /^(durationMs|duration_ms|elapsedMs)$/.test(key ?? "")) return "<DUR>";
		if (typeof value === "string") {
			if (UUID.test(value)) return idFor(value);
			if (ISO_TIME.test(value)) return "<TIME>";
		}
		return value;
	};
	const requests = run.requests.map((request) => {
		const headers = {};
		for (const name of Object.keys(request.headers).sort()) {
			if (!DROPPED_HEADERS.test(name)) headers[name.toLowerCase()] = request.headers[name];
		}
		return { method: request.method, url: request.url, headers, body: request.body };
	});
	return walk({ requests, events: run.events, result: run.result ?? null, error: run.error ?? null });
}
