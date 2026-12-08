import { execFileSync } from "node:child_process";

export function buildRustRunner(root, manifest, example) {
	const output = execFileSync("cargo", ["build", "--offline", "--locked", "--quiet", "--manifest-path", manifest,
		"--example", example, "--message-format=json-render-diagnostics"], {
		cwd: root,
		encoding: "utf8",
		stdio: ["ignore", "pipe", "inherit"],
		maxBuffer: 64 * 1024 * 1024,
	});
	const artifact = output.trim().split("\n").map((line) => JSON.parse(line)).find((message) =>
		message.reason === "compiler-artifact" && message.target.name === example && message.executable);
	if (!artifact) throw new Error(`Cargo did not report an executable for ${example}`);
	return (...args) => JSON.parse(execFileSync(artifact.executable, args, {
		cwd: root,
		encoding: "utf8",
		stdio: ["ignore", "pipe", "inherit"],
		maxBuffer: 64 * 1024 * 1024,
	}));
}
