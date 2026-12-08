import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { isMain } from "../../is-main.mjs";
import { normalizeRun } from "./normalize.mjs";
import { referenceOutput } from "../reference.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../../../..");
const casesDir = join(root, "tests", "pi-parity", "app-cases");

function distRoot() {
	if (process.env.PI_UPSTREAM_ROOT) return resolve(process.env.PI_UPSTREAM_ROOT);
	if (existsSync(join(root, "packages", "coding-agent", "dist"))) return root;
	const common = execFileSync("git", ["rev-parse", "--path-format=absolute", "--git-common-dir"], { cwd: root, encoding: "utf8" }).trim();
	return dirname(common);
}

const originalRoot = distRoot();
const packageDir = join(originalRoot, "packages", "coding-agent");
const dist = (path) => import(pathToFileURL(join(packageDir, "dist", path)).href);

const [{ createAgentSession }, { DefaultResourceLoader }, { SettingsManager }, { SessionManager }, { builtInExtensions }, { ENV_AGENT_DIR }, { getModel }] = await Promise.all([
	dist("core/sdk.js"),
	dist("core/resource-loader.js"),
	dist("core/settings-manager.js"),
	dist("core/session-manager.js"),
	dist("extensions/index.js"),
	dist("config.js"),
	import(pathToFileURL(join(originalRoot, "packages", "ai", "dist", "compat.js")).href),
]);

export async function capture(sandbox) {
	const home = join(sandbox, "home");
	const agentDir = join(home, ".pixy", "agent");
	process.env.HOME = home;
	process.env.USERPROFILE = home;
	process.env[ENV_AGENT_DIR] = agentDir;
	const settingsManager = SettingsManager.create(sandbox, agentDir);
	const resourceLoader = new DefaultResourceLoader({
		cwd: sandbox,
		agentDir,
		settingsManager,
		extensionFactories: builtInExtensions,
		noSkills: false,
	});
	await resourceLoader.reload();
	const { session } = await createAgentSession({
		cwd: sandbox,
		agentDir,
		model: getModel("anthropic", "claude-sonnet-4-6"),
		settingsManager,
		sessionManager: SessionManager.inMemory(sandbox),
		resourceLoader,
	});
	try {
		return {
			systemPrompt: session.systemPrompt,
			tools: session.agent.state.tools.map((tool) => ({
				name: tool.name,
				label: tool.label,
				description: tool.description,
				parameters: tool.parameters,
				...(tool.constrainedSampling === undefined ? {} : { constrainedSampling: tool.constrainedSampling }),
				...(tool.outputSchema === undefined ? {} : { outputSchema: tool.outputSchema }),
			})),
		};
	} finally {
		session.dispose();
	}
}

if (isMain(import.meta.url)) {
	const outDir = referenceOutput();
	const prefix = process.argv[3];
	mkdirSync(outDir, { recursive: true });
	for (const entry of readdirSync(casesDir).filter((name) => name.endsWith(".in")).sort()) {
		const name = entry.slice(0, -".in".length);
		if (prefix && !name.startsWith(prefix)) continue;
		const sandbox = realpathSync(mkdtempSync(join(tmpdir(), "pixy-system-prompt-")));
		try {
			cpSync(join(casesDir, entry), sandbox, { recursive: true });
			const run = normalizeRun(JSON.parse(JSON.stringify(await capture(sandbox))), { sandbox, packageDir });
			writeFileSync(join(outDir, `${name}.json`), `${JSON.stringify(run, null, 2)}\n`);
			console.log(`recorded ${name}`);
		} finally {
			rmSync(sandbox, { recursive: true, force: true });
		}
	}
	process.exit(0);
}
