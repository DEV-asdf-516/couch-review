#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { readdirSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const files = readdirSync(root, { recursive: true })
  .filter((f) => f.endsWith('.mjs') && !f.split(/[\\/]/).includes('node_modules'))
  .sort();
let failed = 0;
for (const file of files) {
  const run = spawnSync(process.execPath, ['--check', join(root, file)], { encoding: 'utf8' });
  if (run.status !== 0) {
    failed++;
    process.stdout.write(`syntax ${file}\n${run.stderr}`);
  }
}
const doc = spawnSync(process.execPath, [join(root, 'scripts', 'rules-doc.mjs'), '--check'], { encoding: 'utf8' });
process.stdout.write(doc.stdout + doc.stderr);
if (doc.status !== 0) failed++;
console.log(failed ? `lint: FAIL errors=${failed}` : `lint: ok files=${files.length}`);
process.exitCode = failed ? 1 : 0;
