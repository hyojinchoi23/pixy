import { existsSync, realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";

/** 이 모듈 URL이 `node <파일>`로 직접 실행된 진입점인지 Node 버전과 무관하게 판정한다. */
export function isMain(moduleUrl) {
	const entry = process.argv[1];
	return Boolean(entry) && existsSync(entry) && realpathSync(entry) === realpathSync(fileURLToPath(moduleUrl));
}
