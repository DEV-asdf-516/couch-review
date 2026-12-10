import { chmodSync, copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const [platform, binary, outDir] = process.argv.slice(2);
const root = new URL('..', import.meta.url);
const manifest = JSON.parse(readFileSync(new URL('package.json', root), 'utf8'));
const name = `couch-handover-${platform}`;
const version = manifest.optionalDependencies[name];
if (!version || !binary || !outDir) {
  console.error('usage: node npm/platform-package.mjs <darwin-arm64|darwin-x64|linux-arm64|linux-x64> <binary> <out-dir>');
  process.exit(2);
}

const [os, cpu] = platform.split('-');
const dir = join(outDir, name);
mkdirSync(join(dir, 'bin'), { recursive: true });
copyFileSync(binary, join(dir, 'bin/couch-handover'));
chmodSync(join(dir, 'bin/couch-handover'), 0o755);
copyFileSync(new URL('LICENSE', root), join(dir, 'LICENSE'));
writeFileSync(join(dir, 'README.md'), `# ${name}\n\nPrebuilt couch-handover binary for ${platform}. Installed by [couch-skills](https://www.npmjs.com/package/couch-skills).\n`);
writeFileSync(join(dir, 'package.json'), `${JSON.stringify({
  name,
  version,
  description: `couch-handover binary for ${platform}`,
  license: manifest.license,
  repository: manifest.repository,
  os: [os],
  cpu: [cpu],
  files: ['bin/'],
}, null, 2)}\n`);
console.log(dir);
