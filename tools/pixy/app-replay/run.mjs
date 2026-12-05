import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stageCases, stageOriginal } from './stage.mjs';

const root = fileURLToPath(new URL('../../../', import.meta.url));
const [binary, ...extra] = process.argv.slice(2);
if (!binary || extra.length) {
  console.error('usage: node tools/pixy/app-replay/run.mjs <pixy-binary>');
  process.exit(2);
}

const reports = resolve(process.env.PIXY_APP_REPORT_DIR || join(root, '.artifacts', 'app-replay'));
mkdirSync(reports, { recursive: true });
const work = mkdtempSync(join(reports, 'cases-'));

function runAppCheck(command, options, env, pixy) {
  const staged = join(work, command);
  const cases = stageCases(root, staged, { pixy });
  if (!pixy) stageOriginal(root, staged);
  const result = spawnSync('bash', [
    join(root, 'tools', 'pixy', 'with-mock.sh'), 'rust-anything', 'app', command, staged, ...options,
  ], { cwd: root, env, stdio: 'inherit' });
  const name = `${command}-report.md`;
  const report = join(cases, name);
  if (existsSync(report)) {
    copyFileSync(report, join(reports, name));
    console.log(join(reports, name));
  }
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`rust-anything app ${command} exited with ${result.signal ?? result.status}`);
}

const originalEnv = { ...process.env };
delete originalEnv.MOCK_LLM_MODE;
const checks = {
  drift: () => runAppCheck('drift', [], originalEnv, false),
  replay: () => {
    const build = "'" + realpathSync(binary).replaceAll("'", "'\\''") + "'";
    runAppCheck('replay', ['--build', build], { ...process.env, MOCK_LLM_MODE: 'pixy' }, true);
  },
  'default-tools': () => {
    const result = spawnSync(process.execPath, [
      fileURLToPath(new URL('./default-tools.mjs', import.meta.url)), realpathSync(binary),
    ], { cwd: root, stdio: 'inherit' });
    if (result.error) throw result.error;
    if (result.status !== 0) throw new Error(`default-tools check exited with ${result.signal ?? result.status}`);
  },
};

try {
  for (const [command, check] of Object.entries(checks)) {
    try {
      check();
    } catch (error) {
      console.error(`app ${command}: ${error.message}`);
      process.exitCode = 1;
    }
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}
