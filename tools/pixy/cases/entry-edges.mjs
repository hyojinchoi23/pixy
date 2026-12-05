#!/usr/bin/env node
const MOCK = `http://127.0.0.1:${process.env.MOCK_LLM_PORT || 47431}`;
const env = { HOME: "home", USERPROFILE: "home", PIXY_CODING_AGENT_DIR: "home/.pixy/agent" };

const models = {
	providers: {
		mock: {
			baseUrl: `${MOCK}/s/hello`,
			api: "openai-completions",
			apiKey: "test-key",
			models: [{ id: "mock-1", name: "Mock 1", contextWindow: 128000, maxTokens: 4096 }],
		},
	},
};
const agentFiles = {
	"home/.pixy/agent/models.json": `${JSON.stringify(models, null, 2)}\n`,
	"home/.pixy/agent/settings.json": `${JSON.stringify({ transport: "sse" }, null, 2)}\n`,
};
const session = `${[
	{ type: "session", version: 3, id: "abc12345-0000-4000-8000-000000000001", timestamp: "2026-01-01T00:00:00.000Z", cwd: "." },
	{ type: "message", id: "a1b2c3d4", parentId: null, timestamp: "2026-01-01T00:00:01.000Z", message: { role: "user", content: "hi", timestamp: 1 } },
]
	.map((entry) => JSON.stringify(entry))
	.join("\n")}\n`;
const run = ["--model", "mock/mock-1", "--no-session", "-p", "run the check"];

const cases = [
	{ name: "edge-version", args: ["--version"], env, files: {} },
	{ name: "edge-help", args: ["--help"], env, files: agentFiles },
	{ name: "edge-list-models", args: ["--list-models"], env, files: agentFiles },
	{ name: "edge-list-models-search", args: ["--list-models", "mock"], env, files: agentFiles },
	{ name: "edge-list-models-none", args: ["--list-models", "zzzz"], env, files: agentFiles },
	{ name: "edge-export", args: ["--export", "home/s.jsonl", "home/exported-session.html"], env, files: { "home/s.jsonl": session } },
	{ name: "edge-export-missing", args: ["--export", "nope.jsonl"], env, files: {} },
	{ name: "edge-list-empty", args: ["list"], env, files: {} },
	{ name: "edge-install-local", args: ["install", "./pkg"], env, files: { "pkg/readme.txt": "x\n" } },
	{ name: "edge-install-local-missing", args: ["install", "./nope"], env, files: {} },
	{ name: "edge-remove-unknown", args: ["remove", "./nope"], env, files: {} },
	{ name: "edge-install-unknown-option", args: ["install", "x", "--bogus"], env, files: {} },
	{ name: "edge-update-extension-missing", args: ["update", "--extension", "./nope"], env, files: {} },
	{ name: "edge-update-extension-local", args: ["update", "--extension", "./pkg"], env, files: { "pkg/readme.txt": "x\n", "home/.pixy/agent/settings.json": `${JSON.stringify({ packages: ["../../../pkg"] }, null, 2)}\n` } },
	{ name: "edge-auth-login-noninteractive", args: ["auth", "login", "openai"], env, files: agentFiles },
	{ name: "edge-auth-login-usage", args: ["auth", "login"], env, files: agentFiles },
	{ name: "edge-auth-login-unknown", args: ["auth", "login", "zzz"], env, files: agentFiles },
	{ name: "edge-auth-login-flags", args: ["auth", "login", "openai", "--api-key", "--no-browser"], env, files: agentFiles },
	{ name: "edge-update-help", args: ["update", "--help"], env, files: {} },
	{ name: "edge-update-conflict", args: ["update", "--models", "--all"], env, files: {} },
	{ name: "edge-config-help", args: ["config", "--help"], env, files: {} },
	{ name: "edge-auth-help", args: ["auth", "--help"], env, files: {} },
	{ name: "edge-auth-check-ready", args: ["auth", "check", "--provider", "mock", "--json"], env, files: agentFiles },
	{ name: "edge-auth-check-missing", args: ["auth", "check", "--provider", "nope"], env, files: agentFiles },
	{ name: "edge-auth-check-args", args: ["auth", "check"], env, files: agentFiles },
	{ name: "edge-auth-print-api-key", args: ["auth", "print-api-key", "--provider", "mock"], env, files: agentFiles },
	{ name: "edge-auth-print-api-key-model-config", args: ["auth", "print-api-key", "--model", "mock/mock-1"], env, files: agentFiles },
	{ name: "edge-auth-logout-unknown", args: ["auth", "logout", "zzz"], env, files: agentFiles },
	{ name: "edge-mcp-list", args: ["mcp", "list", "--json"], env, files: agentFiles },
	{ name: "edge-print-file-arg", args: ["--model", "mock/mock-1", "--no-session", "-p", "@note.txt", "run the check"], env, files: { ...agentFiles, "note.txt": "note body\n" } },
	{ name: "edge-print-file-missing", args: ["--model", "mock/mock-1", "--no-session", "-p", "@gone.txt", "run the check"], env, files: agentFiles },
	{ name: "edge-print-provider-model", args: ["--provider", "mock", "--model", "mock-1", "--no-session", "-p", "run the check"], env, files: agentFiles },
	{ name: "edge-print-provider-only", args: ["--provider", "mock", "--no-session", "-p", "run the check"], env, files: agentFiles },
	{ name: "edge-print-models-scope", args: ["--models", "mock/mock-1", "--no-session", "-p", "run the check"], env, files: agentFiles },
	{ name: "edge-print-thinking-warning", args: ["--thinking", "bogus", ...run], env, files: agentFiles },
	{ name: "edge-print-unknown-flag", args: ["--bogus-flag", ...run], env, files: agentFiles },
	{ name: "edge-print-api-key", args: ["--api-key", "other-key", ...run], env, files: agentFiles },
	{ name: "edge-print-api-key-no-model", args: ["--api-key", "other-key", "--no-session", "-p", "run the check"], env, files: agentFiles },
	{ name: "edge-print-benchmark", args: run, env: { ...env, PI_STARTUP_BENCHMARK: "1" }, files: agentFiles },
	{ name: "edge-print-offline", args: ["--offline", ...run], env, files: agentFiles },
	{ name: "edge-print-no-model", args: ["--no-session", "-p", "run the check"], env, files: {} },
	{ name: "edge-print-skill-path", args: ["--skill", "skills/demo", ...run], env, files: { ...agentFiles, "skills/demo/SKILL.md": "---\nname: demo\ndescription: Demo skill for the check\n---\nBody\n" } },
	{ name: "edge-print-no-skills", args: ["--no-skills", ...run], env, files: agentFiles },
	{ name: "edge-print-trust-skipped", args: run, env, files: { ...agentFiles, ".pixy/skills/proj/SKILL.md": "---\nname: proj\ndescription: Project skill\n---\nBody\n" } },
	{ name: "edge-print-trust-approved", args: ["--approve", ...run], env, files: { ...agentFiles, ".pixy/skills/proj/SKILL.md": "---\nname: proj\ndescription: Project skill\n---\nBody\n" } },
	{ name: "edge-print-fork-missing", args: ["--fork", "nope", "--model", "mock/mock-1", "-p", "run the check"], env, files: agentFiles },
	{ name: "edge-print-fork-conflict", args: ["--fork", "a", "--no-session", ...run], env, files: agentFiles },
	{ name: "edge-print-name-empty", args: ["--name", "  ", ...run], env, files: agentFiles },
	{ name: "edge-rpc-file-arg", args: ["--mode", "rpc", "@x.txt"], env, files: agentFiles },
];

for (const entry of cases) process.stdout.write(`${JSON.stringify(entry)}\n`);
