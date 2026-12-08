import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { describe, test } from "node:test";
import { checkPiNames, compareFindings, scanPiNames } from "./pi-names.mjs";

function findings(path, source) {
	return scanPiNames(path, source).map(({ rule, symbol, token }) => [rule, symbol, token]);
}

describe("product name gate", () => {
	test("distinguishes Rust identifiers, keys, path components, and product values", () => {
		assert.deepEqual(findings("crates/app/src/assets.rs", `
const MISSING: &str = "Set PI_PACKAGE_DIR";
fn load() {
    environment.env("PI_NEW_FEATURE");
    let config = package["piConfig"];
    let dir = r#"~/.pi/agent"#;
    let ua = format!("pi/{version}");
    let name = "pi";
    let _ = read_pi_manifest(config);
}`), [
			["env-key", "MISSING", "PI_PACKAGE_DIR"],
			["env-key", "load", "PI_NEW_FEATURE"],
			["name", "load", "piConfig"],
			["path", "load", ".pi"],
			["name", "load", "pi/"],
			["name", "load", "pi"],
			["identifier", "load", "read_pi_manifest"],
		]);
	});

	test("detects old bridge tags and direct Pixy environment reads", () => {
		assert.deepEqual(findings("crates/ext-host/src/prelude.js", `
function boot() {
	call('pi.exec');
	call(\`pi.fs.\${operation}\`);
	manifest.piConfig;
	process.env.PIXY_OFFLINE;
}`), [
			["name", "boot", "pi.exec"],
			["name", "boot", "pi.fs."],
			["identifier", "boot", "piConfig"],
			["env-access", "boot", "PIXY_OFFLINE"],
		]);
	});

	test("detects legacy extension bindings in code", () => {
		assert.deepEqual(findings("crates/core/src/extensions/native.rs", `
fn start(pi: &ExtensionAPI) {
    pi.register_tool(tool);
}
`), [
			["identifier", "start", "pi"],
			["identifier", "start", "pi"],
		]);
		assert.deepEqual(findings("package/examples/example.js", `
export default function extension(pi) {
    pi.registerTool(tool);
}
`), [
			["identifier", "extension", "pi"],
			["identifier", "extension", "pi"],
		]);
	});

	test("locates Rust members and reports exact tokens in Windows paths and versioned values", () => {
		assert.deepEqual(findings("crates/core/src/config.rs", String.raw`
impl<'a> Loader<'a> {
    fn load(factory: impl Fn()) {
        let dir = "C:\\agent\\.pi\\sessions";
        let ua = "pi/1.7.0";
        let override_dir = option_env!("PIXY_PACKAGE_DIR");
    }
}
`), [
			["path", "Loader::load", ".pi"],
			["name", "Loader::load", "pi/"],
			["env-access", "Loader::load", "PIXY_PACKAGE_DIR"],
		]);
	});

	test("accepts math, partial words, LaTeX, and user text", () => {
		assert.deepEqual(findings("crates/tui/src/example.rs", String.raw`
fn render() {
    let pi = std::f64::consts::PI;
    let command = r"latex \\pi";
    let message = "You are pi. Type api to continue.";
    let file = "input.pi.csv";
    let glyph = match command { "pi" => "π", "Pi" => "Π", _ => "?" };
    let app = "pixy";
    let root = "~/.pixy";
}
`), []);
		assert.deepEqual(findings("crates/tui/src/example.rs", 'const APP_NAME: &str = "Pi";'), [
			["name", "APP_NAME", "Pi"],
		]);
	});

	test("detects prose and identifier word fragments within product source", () => {
		assert.deepEqual(findings("crates/ext-host/src/modules.rs", String.raw`
fn resolve() {
    let message = r#"npm packages and Pi packages (Pi-based)"#;
    let message = "Error:\nPi packages";
    let modes = (SkillDiscoveryMode::Pi, PiConfig, pi_dir, readPiConfig, HTTPPiConfig);
    let unrelated = (Pixy, pixy, api, pipe, Pipeline, PI, snipIt);
    let words = "Pixy, Pipeline, api, πPi, Piβ, Pi_2, éPi";
}
`), [
			["name", "resolve", "Pi"],
			["name", "resolve", "Pi"],
			["name", "resolve", "Pi"],
			["identifier", "resolve", "Pi"],
			["identifier", "resolve", "PiConfig"],
			["identifier", "resolve", "pi_dir"],
			["identifier", "resolve", "readPiConfig"],
			["identifier", "resolve", "HTTPPiConfig"],
		]);
		assert.deepEqual(findings("crates/app/src/assets.rs", 'const HELP: &str = "Pi packages";'), [
			["name", "HELP", "Pi"],
		]);
		assert.deepEqual(findings("package/examples/example.js", 'const pi_dir = "Pi packages";'), []);
	});

	test("counts repeated legacy spellings within one string", () => {
		assert.deepEqual(findings("crates/tui/src/terminal.rs", String.raw`
const MARKERS: &str = "\x1b_pi:c\x07\x1b_pi:c\x07";
const HELP: &str = "Options:\nPI_OFFLINE\nPI_OFFLINE";
`), [
			["name", "MARKERS", "\x1b_pi:c\x07"],
			["name", "MARKERS", "\x1b_pi:c\x07"],
			["env-key", "HELP", "PI_OFFLINE"],
			["env-key", "HELP", "PI_OFFLINE"],
		]);
	});

	test("checks the package output and embedded files while leaving user fixtures out", (t) => {
		const root = mkdtempSync(join(import.meta.dirname, ".pi-name-test-"));
		t.after(() => rmSync(root, { recursive: true, force: true }));
		function write(path, source) {
			const file = join(root, path);
			mkdirSync(dirname(file), { recursive: true });
			writeFileSync(file, source);
		}
		write("tools/pixy/package.sh", `mkdir -p "$2/export-html" "$2/examples" "$2/docs"
cp packages/coding-agent/examples/original.js "$2/examples/"
cp packages/coding-agent/docs/original.md "$2/docs/"
cp pixy-assets/example.js "$2/examples/"
cp pixy-assets/template.html "$2/export-html/"
cp pixy-assets/package.json "$2/"
`);
		write("packages/coding-agent/examples/original.js", "call('pi.exec');\n");
		write("packages/coding-agent/docs/original.md", "Start Pi in your project.\n\n\`pi --help\`\n");
		write("packages/coding-agent/unshipped.js", "call('pi.exec');\n");
		write("packages/coding-agent/embedded.js", "call('pi.http.fetch');\n");
		write("crates/app/src/assets.rs", 'const ASSET: &str = include_str!("../../../packages/coding-agent/embedded.js");');
		write("pixy-assets/example.js", "function extension() { call('pi.exec'); }");
		write("pixy-assets/template.html", `
<meta name="pi-share-base-url" content="https://pi.dev/session/">
<script>const originator = "pi";</script>`);
		write("pixy-assets/package.json", '{"bin": {"pi": "cli.js"}, "piConfig": {}}');
		write("crates/core/src/core/extensions/js/api.js", "function startup() { call('pi.on'); }");
		write("crates/core/tests/fixtures/user.json", '{"name":"pi","env":"PI_OFFLINE","path":"~/.pi"}');
		write("tests/pi-parity/app-cases/recorded.stdout", 'PI_OFFLINE pi.exec ~/.pi');
		write("tests/pi-parity/rpc-cases/recorded.json", '{"name":"pi"}');
		const result = checkPiNames(root, [], []);
		assert.deepEqual(result.map(({ path, token }) => [path, token]).sort(), [
			["crates/core/src/core/extensions/js/api.js", "pi.on"],
			["embedded/packages/coding-agent/embedded.js", "pi.http.fetch"],
			["package/docs/original.md", "Pi"],
			["package/docs/original.md", "pi"],
			["package/examples/example.js", "pi.exec"],
			["package/examples/original.js", "pi.exec"],
			["package/export-html/template.html", "pi-share-base-url"],
			["package/export-html/template.html", "https://pi.dev/session/"],
			["package/export-html/template.html", "pi"],
			["package/package.json", "pi"],
			["package/package.json", "piConfig"],
		].sort());
	});

	test("requires exact symbol, token and count and rejects stale entries", () => {
		const [one] = scanPiNames("crates/app/src/assets.rs", 'const NAME: &str = "pi";');
		const { line, ...location } = one;
		const baseline = [{ ...location, count: 1 }];
		assert.deepEqual(compareFindings([one], baseline, []), []);
		assert.deepEqual(compareFindings([one, one], baseline, []).map((i) => i.problem), ["unexpected"]);
		assert.deepEqual(compareFindings([{ ...one, symbol: "OTHER" }], baseline, []).map((i) => i.problem), [
			"unexpected", "unused baseline",
		]);
		assert.deepEqual(compareFindings([], baseline, []).map((i) => i.problem), ["unused baseline"]);
		assert.deepEqual(compareFindings([one], [{ ...location, count: 2 }], []).map((i) => i.count), [1]);
		assert.throws(() => compareFindings([one], [...baseline, ...baseline], []), /duplicate/);
	});

	test("limits external exceptions to the documented token and location", () => {
		const path = "crates/core/src/catalog.rs";
		const hits = scanPiNames(path, `
const BASE_URL: &str = "https://pi.dev";
const SHARE: &str = "https://pi.dev/session/";
const QUERY: &str = "pi-version";
`);
		const { line, ...location } = hits[0];
		const exception = { ...location, count: 1, id: "catalog.baseUrl", evidence: "ADR-072" };
		assert.deepEqual(compareFindings(hits, [], [exception]).map((i) => i.token), [
			"https://pi.dev/session/", "pi-version",
		]);
		assert.deepEqual(compareFindings(hits.slice(1), [], [exception]).map((i) => i.problem), [
			"unexpected", "unexpected", "unused exception",
		]);
		assert.throws(() => compareFindings(hits, [], [{ ...exception, id: "provider.attributionUrl" }]), /external/);
		assert.throws(() => compareFindings(hits, [], [{ ...exception, evidence: "" }]), /evidence/);
	});
});
