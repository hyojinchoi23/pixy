// 사용법: node tools/pixy/checks/pi-name-prune.mjs
// 이름 잔재 기준 목록에서 이미 사라진 항목을 지우고 줄어든 횟수를 반영한다. 새 항목은 더하지 않는다.
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { scanPackage, scanSources } from "./pi-names.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..", "..", "..");
const baselinePath = join(here, "pi-name-baseline.json");
const baseline = JSON.parse(readFileSync(baselinePath, "utf8"));
const key = (entry) => [entry.rule, entry.path, entry.symbol, entry.token].join("\u0000");
const seen = new Map();
for (const hit of [...scanSources(root), ...scanPackage(root)]) seen.set(key(hit), (seen.get(key(hit)) ?? 0) + 1);
const pruned = baseline
	.map((entry) => ({ ...entry, count: Math.min(entry.count, seen.get(key(entry)) ?? 0) }))
	.filter((entry) => entry.count > 0);
const entries = pruned.map((entry) => `  ${JSON.stringify(entry).replaceAll("\":", "\": ").replaceAll(",\"", ", \"").replace(/^\{/, "{ ").replace(/\}$/, " }")}`);
writeFileSync(baselinePath, entries.length === 0 ? "[]\n" : `[\n${entries.join(",\n")}\n]\n`);
console.log(`기준 항목 ${baseline.length} → ${pruned.length}`);
