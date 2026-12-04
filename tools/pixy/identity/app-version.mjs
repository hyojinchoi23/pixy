import { execFileSync } from 'node:child_process';
import { realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

export function appVersion() {
  const manifest = realpathSync(fileURLToPath(new URL('../../../crates/identity/Cargo.toml', import.meta.url)));
  const metadata = JSON.parse(execFileSync('cargo', [
    'metadata', '--offline', '--no-deps', '--format-version', '1', '--manifest-path', manifest,
  ], { encoding: 'utf8' }));
  const identity = metadata.packages.find((pkg) => realpathSync(pkg.manifest_path) === manifest);
  if (!identity) throw new Error(`Pixy version source not found in cargo metadata: ${manifest}`);
  return identity.version;
}
