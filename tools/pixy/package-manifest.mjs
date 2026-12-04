import { readFileSync, writeFileSync } from 'node:fs';
import { originalName, productName } from './identity/names.mjs';

const [source, output, suffix] = process.argv.slice(2);
const manifest = JSON.parse(readFileSync(source, 'utf8'));
const executable = productName('app.executable') + suffix;
delete manifest[originalName('app.packageConfig')];
manifest[productName('app.packageConfig')] = {
  name: productName('app.executable'),
  configDir: productName('app.configDir'),
};
manifest.name = productName('app.packageName');
manifest.bin = { [productName('app.binKey')]: executable };
writeFileSync(output, JSON.stringify(manifest, null, '\t') + '\n');
process.stdout.write(executable);
