export default async function* nodeTestNames(source) {
	const stacks = new Map();
	const tests = [];
	for await (const event of source) {
		const data = event.data ?? {};
		const file = data.file ?? "";
		if (!stacks.has(file)) stacks.set(file, []);
		const stack = stacks.get(file);
		if (event.type === "test:start") {
			stack.length = data.nesting;
			stack[data.nesting] = data.name;
		} else if ((event.type === "test:pass" || event.type === "test:fail") && data.details?.type !== "suite") {
			tests.push({ file, name: [...stack.slice(0, data.nesting), data.name].join(" > ") });
		}
	}
	yield `${JSON.stringify(tests)}\n`;
}
