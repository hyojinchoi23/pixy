export function scenarioArgs(args, pixy) {
	if (!pixy) return args;
	const end = args.indexOf("--");
	const options = end < 0 ? args.length : end;
	const exclusions = new Set(args.flatMap((arg, at) => (at < options - 1 && (arg === "--exclude-tools" || arg === "-xt") ? [at + 1] : [])));
	if (!exclusions.size) return ["--exclude-tools", "ask", ...args];
	return args.map((arg, at) => (exclusions.has(at) ? `${arg},ask` : arg));
}
