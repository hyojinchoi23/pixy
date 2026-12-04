import { originalName, productName } from '../identity/names.mjs';

export function applySelfUpdateRemoval(file, source, active) {
  const mainHelp = file === 'edge-help.stdout';
  const updateHelp = file === 'edge-update-help.stdout';
  const updateConflict = file === 'edge-update-conflict.stderr';
  if (!mainHelp && !updateHelp && !updateConflict) return source;
  const name = (id) => (active.has(id) ? productName : originalName)(id);
  const app = name('app.executable');
  const target = name('cli.updateSelfTarget');
  const targets = name('cli.updateTargetsUsage');
  const update = name('cli.updateSelfDescription');
  const oldUsage = `${app} update ${targets} [--self|--extensions|--models|--all] [--extension <source>] [--approve|--no-approve] [--force]`;
  const newUsage = `${app} update [source] [--extensions|--models] [--extension <source>] [--approve|--no-approve]`;
  const replacements = updateConflict ? [
    ['--all cannot be combined with --self, --extensions, --models, or --extension', 'Unknown option --all for "update".'],
    [`Usage: ${oldUsage}`, `Use "${app} --help" or "${newUsage}".`],
  ] : mainHelp ? [
    [`  ${app} update ${targets}   ${update}, extensions, or model catalogs`, `  ${`${app} update [source]`.padEnd(30)} Update extensions or refresh model catalogs`],
    [`  ${name('env.selfUpdateCommand')}           - Command ${name('cli.updateCommand')} runs to ${name('cli.updateSelfDescriptionLowercase')} ({packageName}, {version}, {installSpec})`],
  ] : [
    [`  ${oldUsage}`, `  ${newUsage}`],
    [`${update}, installed packages, or model catalogs.`, 'Update installed packages or refresh model catalogs.'],
    [`  --self                  ${update} only (default when no target is given)`],
    [`  --all                   ${update} and installed packages`],
    [`  --force                 Reinstall ${target} even if the current version is latest`],
    [`  ${app} update                ${update} only`],
    [`  ${app} update --all          ${update} and all extensions`],
    [`  ${app} update ${target}             ${update} only (self works as alias to ${target})`],
  ];
  const lines = source.split(/(\r?\n)/);
  for (const [before, after] of replacements) {
    const matches = lines.flatMap((line, index) => line === before ? [index] : []);
    if (matches.length !== 1) throw new Error(`${file}: ADR-073 expected one recorded line: ${before}`);
    if (after === undefined) {
      lines.splice(matches[0], 2);
    } else {
      lines[matches[0]] = after;
    }
  }
  return lines.join('');
}
