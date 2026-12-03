#!/usr/bin/env node
import { randomUUID } from "node:crypto";
import { chmodSync, closeSync, existsSync, mkdirSync, openSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = realpathSync(resolve(dirname(fileURLToPath(import.meta.url)), "..", ".."));
const target = process.argv[2];
if (!target) {
	console.error("usage: import-codex-auth.mjs <agent-dir>");
	process.exit(2);
}
let ancestor = resolve(target);
const suffix = [];
for (;;) {
	try {
		ancestor = realpathSync(ancestor);
		break;
	} catch (error) {
		const parent = dirname(ancestor);
		if (error.code !== "ENOENT" || ancestor === parent) throw error;
		suffix.unshift(basename(ancestor));
		ancestor = parent;
	}
}
const agentDir = join(ancestor, ...suffix);
const caseInsensitive = process.platform === "darwin" || process.platform === "win32";
const repoPath = caseInsensitive ? repoRoot.toLowerCase() : repoRoot;
const targetPath = caseInsensitive ? agentDir.toLowerCase() : agentDir;
if (targetPath === repoPath || targetPath.startsWith(repoPath + sep)) {
	console.error(`refusing to write credentials inside the repository: ${agentDir}`);
	process.exit(2);
}

const codexHome = process.env.CODEX_HOME ?? join(homedir(), ".codex");
const source = JSON.parse(readFileSync(join(codexHome, "auth.json"), "utf8"));
const access = source?.tokens?.access_token;
const accountId = source?.tokens?.account_id;
if (typeof access !== "string" || typeof accountId !== "string") {
	console.error("~/.codex/auth.json has no ChatGPT sign-in tokens");
	process.exit(1);
}

const payload = JSON.parse(Buffer.from(access.split(".")[1], "base64url").toString("utf8"));
const expires = payload.exp * 1000 - 5 * 60 * 1000;
const hoursLeft = (expires - Date.now()) / 3_600_000;
if (hoursLeft <= 0) {
	console.error("the Codex access token has expired; run codex once so it refreshes, then import again");
	process.exit(1);
}

const authPath = join(agentDir, "auth.json");
const existing = existsSync(authPath) ? JSON.parse(readFileSync(authPath, "utf8")) : {};
existing["openai-codex"] = {
	type: "oauth",
	access,
	refresh: "disabled-for-tests",
	expires,
	accountId,
};
mkdirSync(agentDir, { recursive: true });
const tempPath = join(agentDir, `.auth-${randomUUID()}.tmp`);
const fd = openSync(tempPath, "wx", 0o600);
try {
	try {
		writeFileSync(fd, `${JSON.stringify(existing, null, 2)}\n`);
	} finally {
		closeSync(fd);
	}
	renameSync(tempPath, authPath);
	chmodSync(authPath, 0o600);
} finally {
	rmSync(tempPath, { force: true });
}
console.log(`wrote openai-codex credential to ${authPath} (access token valid for ${hoursLeft.toFixed(1)} h, refresh disabled)`);
