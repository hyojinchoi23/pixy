#!/usr/bin/env node
const MOCK = `http://127.0.0.1:${process.env.MOCK_LLM_PORT || 47431}`;

function base64url(value) {
	return Buffer.from(JSON.stringify(value)).toString("base64url");
}

const codexKey = `${base64url({ alg: "none" })}.${base64url({
	"https://api.openai.com/auth": { chatgpt_account_id: "acct_mock" },
	exp: 4102444800,
})}.sig`;

const apis = [
	{ api: "openai-completions", key: "test-key" },
	{ api: "openai-responses", key: "test-key" },
	{ api: "anthropic-messages", key: "test-key" },
	{ api: "openai-codex-responses", key: codexKey },
];

const scenarios = ["hello", "tool-bash"];

function agentFiles(api, key, scenario) {
	const models = {
		providers: {
			mock: {
				baseUrl: `${MOCK}/s/${scenario}`,
				api,
				apiKey: key,
				models: [{ id: "mock-1", name: "Mock 1", contextWindow: 128000, maxTokens: 4096 }],
			},
		},
	};
	return {
		"home/.pixy/agent/models.json": `${JSON.stringify(models, null, 2)}\n`,
		"home/.pixy/agent/settings.json": `${JSON.stringify({ transport: "sse" }, null, 2)}\n`,
	};
}

const cases = [];
for (const { api, key } of apis) {
	for (const scenario of scenarios) {
		const files = agentFiles(api, key, scenario);
		const env = { HOME: "home", USERPROFILE: "home", PIXY_CODING_AGENT_DIR: "home/.pixy/agent" };
		cases.push({
			name: `print-${api}-${scenario}`,
			args: ["--model", "mock/mock-1", "--no-session", "-p", "run the check"],
			env,
			files,
		});
		cases.push({
			name: `json-${api}-${scenario}`,
			args: ["--model", "mock/mock-1", "--no-session", "--mode", "json", "run the check"],
			env,
			files,
		});
	}
}

{
	const { api, key } = apis[0];
	const files = agentFiles(api, key, "hello");
	const env = { HOME: "home", USERPROFILE: "home", PIXY_CODING_AGENT_DIR: "home/.pixy/agent" };
	cases.push({
		name: `print-session-${api}-hello`,
		args: ["--model", "mock/mock-1", "--session", "home/session.jsonl", "-p", "run the check"],
		env,
		files,
	});
	cases.push({
		name: `json-session-${api}-hello`,
		args: ["--model", "mock/mock-1", "--session", "home/session.jsonl", "--mode", "json", "run the check"],
		env,
		files,
	});
}

for (const entry of cases) process.stdout.write(`${JSON.stringify(entry)}\n`);
