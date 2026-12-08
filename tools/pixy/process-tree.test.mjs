import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { test } from "node:test";
import { runningProcesses, trackProcessTree } from "./process-tree.mjs";

test("reaps a marked descendant that leaves its parent's session before tracking starts", async (t) => {
	const marker = `PIXY_E5_RUN_${randomUUID().replaceAll("-", "")}`;
	const descendant = `
		const { writeSync } = require("node:fs");
		writeSync(1, String(process.pid));
		Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
	`;
	const parent = `
		const { spawn } = require("node:child_process");
		const { writeSync } = require("node:fs");
		const child = spawn(process.execPath, ["-e", ${JSON.stringify(descendant)}], {
			detached: true, stdio: ["ignore", "pipe", "inherit"],
		});
		child.stdout.once("data", (pid) => {
			writeSync(1, pid);
			process.exit(0);
		});
	`;
	const child = spawn(process.execPath, ["-e", parent], {
		env: { ...process.env, [marker]: "1" },
		detached: true, stdio: ["ignore", "pipe", "inherit"],
	});
	const closed = once(child, "close");
	const [output] = await once(child.stdout, "data");
	const pid = Number(output);
	assert.ok(Number.isSafeInteger(pid) && pid > 0);
	t.after(async () => {
		if ((await runningProcesses([pid])).length) {
			try {
				process.kill(pid, "SIGKILL");
			} catch (error) {
				if (error.code !== "ESRCH") throw error;
			}
		}
	});
	assert.deepEqual(await closed, [0, null]);
	assert.deepEqual(await runningProcesses([pid]), [pid]);

	const terminate = trackProcessTree(child, `${marker}=1`);
	await terminate();
	assert.deepEqual(await runningProcesses([pid]), []);
});

test("rescans after a process vanishes during marker lookup", async () => {
	const proc = { pid: 100, exitCode: 0, signalCode: null };
	const child = { pid: 101, parent: 1, session: 101, started: "child", state: "R", marked: true };
	const signals = [];
	let vanished = false;
	let reaped = false;
	const terminate = trackProcessTree(proc, "test-marker", {
		async readTable(_root, _signal, marker) {
			if (!marker || reaped) return { rows: [], conclusive: true };
			if (!vanished) {
				vanished = true;
				return { rows: [], conclusive: false };
			}
			return { rows: [child], conclusive: true };
		},
		sendSignal(pid, signal) {
			signals.push([pid, signal]);
			if (signal === "SIGSTOP") child.state = "T";
			if (signal === "SIGKILL") reaped = true;
		},
	});

	await terminate();
	assert.deepEqual(signals, [[child.pid, "SIGSTOP"], [child.pid, "SIGKILL"]]);
});
