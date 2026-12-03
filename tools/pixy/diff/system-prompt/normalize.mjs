export function normalizeRun(run, { sandbox, packageDir }) {
	const replacements = [[packageDir, "<PKG>"], [sandbox, "<CWD>"]].filter(([from]) => from);
	const walk = (value) => {
		if (Array.isArray(value)) return value.map(walk);
		if (value && typeof value === "object") {
			return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, walk(item)]));
		}
		if (typeof value === "string") {
			return replacements.reduce((text, [from, to]) => text.split(from).join(to), value);
		}
		return value;
	};
	return walk(run);
}
