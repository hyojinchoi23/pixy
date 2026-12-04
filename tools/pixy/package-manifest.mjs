import { readFileSync, writeFileSync } from 'node:fs';
import { appVersion } from './identity/app-version.mjs';
import { productName } from './identity/names.mjs';

const [source, output, suffix] = process.argv.slice(2);
const { description, keywords, author, license } = JSON.parse(readFileSync(source, 'utf8'));
const executable = productName('app.executable') + suffix;
const manifest = {
  name: productName('app.packageName'),
  version: appVersion(),
  description,
  [productName('app.packageConfig')]: {
    name: productName('app.executable'),
    configDir: productName('app.configDir'),
  },
  bin: { [productName('app.binKey')]: executable },
  keywords,
  author,
  license,
  repository: { type: 'git', url: productName('app.repositoryUrl') },
};
writeFileSync(output, JSON.stringify(manifest, null, '\t') + '\n');
process.stdout.write(executable);
