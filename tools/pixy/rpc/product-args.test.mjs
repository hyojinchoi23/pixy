import assert from "node:assert/strict";
import test from "node:test";
import { scenarioArgs } from "./product-args.mjs";

test("Pi runs keep the scenario arguments", () => {
	assert.deepEqual(scenarioArgs(["--exclude-tools", "read"], false), ["--exclude-tools", "read"]);
});

test("Pixy runs exclude ask in addition to the scenario's own exclusions", () => {
	assert.deepEqual(scenarioArgs([], true), ["--exclude-tools", "ask"]);
	assert.deepEqual(scenarioArgs(["--tools", "read"], true), ["--exclude-tools", "ask", "--tools", "read"]);
	assert.deepEqual(scenarioArgs(["--exclude-tools", "read"], true), ["--exclude-tools", "read,ask"]);
	assert.deepEqual(scenarioArgs(["-xt", "read", "--", "--exclude-tools"], true), ["-xt", "read,ask", "--", "--exclude-tools"]);
	assert.deepEqual(scenarioArgs(["--", "--exclude-tools", "x"], true), ["--exclude-tools", "ask", "--", "--exclude-tools", "x"]);
	assert.deepEqual(scenarioArgs(["--exclude-tools", "read", "-xt", "write"], true), ["--exclude-tools", "read,ask", "-xt", "write,ask"]);
});
