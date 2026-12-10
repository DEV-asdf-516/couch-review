import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readlinkSync, realpathSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const manifest = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
const platform = `${process.platform}-${process.arch}`;
const tempDir = () => realpathSync(mkdtempSync(join(tmpdir(), 'couch-skills-')));

function packedFiles() {
  const pack = spawnSync('npm', ['pack', '--dry-run', '--json'], { cwd: root, encoding: 'utf8' });
  assert.equal(pack.status, 0, pack.stderr);
  return Object.values(JSON.parse(pack.stdout))[0].files.map((file) => file.path);
}

function unpacked() {
  const dir = join(tempDir(), 'node_modules/couch-skills');
  for (const path of packedFiles()) cpSync(join(root, path), join(dir, path));
  return dir;
}

function install(dir, home, ...skills) {
  return spawnSync(process.execPath, [join(dir, 'bin/couch-skills.mjs'), 'install', ...skills], { encoding: 'utf8', env: { ...process.env, HOME: home } });
}

test('binary package versions match the crate version', () => {
  const crate = readFileSync(join(root, 'couch-handover/Cargo.toml'), 'utf8').match(/^version = "(.+)"$/m)[1];
  for (const [name, version] of Object.entries(manifest.optionalDependencies)) assert.equal(version, crate, name);
});

test('the tarball holds every skill and the report lockfile, without tests or dependencies', () => {
  const files = packedFiles();
  for (const path of ['couch-review/SKILL.md', 'couch-report/SKILL.md', 'couch-report/package-lock.json', 'couch-prose/SKILL.md', 'couch-handover/SKILL.md', 'couch-comments/load.mjs', 'LICENSE']) assert.ok(files.includes(path), path);
  assert.deepEqual(files.filter((path) => /(^|\/)(node_modules|tests|target|\.DS_Store)(\/|$)/.test(path)), []);
});

test('install links a working skill and can be repeated', () => {
  const dir = unpacked();
  const home = tempDir();
  for (let count = 0; count < 2; count += 1) {
    const result = install(dir, home, 'couch-prose');
    assert.equal(result.status, 0, result.stderr);
  }
  const link = join(home, '.claude/skills/couch-prose');
  assert.equal(readlinkSync(link), join(home, '.claude/couch-skills/couch-prose'));
  assert.equal(spawnSync(process.execPath, [join(link, 'check.mjs'), '--rules']).status, 0);
  assert.ok(!existsSync(join(home, '.claude/skills/couch-review')));
});

test('a later install keeps the skills that are already linked', () => {
  const dir = unpacked();
  const home = tempDir();
  const binary = join(tempDir(), 'couch-handover');
  writeFileSync(binary, '#!/bin/sh\necho fake\n');
  const made = spawnSync(process.execPath, [join(root, 'npm/platform-package.mjs'), platform, binary, join(dir, '..')], { encoding: 'utf8' });
  assert.equal(made.status, 0, made.stderr);
  for (const skill of ['couch-handover', 'couch-prose']) {
    const result = install(dir, home, skill);
    assert.equal(result.status, 0, result.stderr);
  }
  const installed = join(home, '.claude/skills/couch-handover/bin/couch-handover');
  assert.ok(statSync(installed).mode & 0o100);
  assert.equal(spawnSync(installed, { encoding: 'utf8' }).stdout, 'fake\n');
});

test('install changes nothing when a skill of the same name exists', () => {
  const dir = unpacked();
  const home = tempDir();
  const elsewhere = tempDir();
  mkdirSync(join(home, '.claude/skills'), { recursive: true });
  symlinkSync(elsewhere, join(home, '.claude/skills/couch-review'));
  const result = install(dir, home, 'couch-prose', 'couch-review');
  assert.equal(result.status, 1);
  assert.match(result.stderr, /skills\/couch-review/);
  assert.equal(readlinkSync(join(home, '.claude/skills/couch-review')), elsewhere);
  assert.ok(!existsSync(join(home, '.claude/couch-skills')));
  assert.equal(lstatSync(join(home, '.claude/skills/couch-prose'), { throwIfNoEntry: false }), undefined);
});

test('install reports a missing binary package and an unknown skill', () => {
  const dir = unpacked();
  const home = tempDir();
  const missing = install(dir, home, 'couch-handover');
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, new RegExp(`couch-handover-${platform}`));
  assert.equal(install(dir, home, 'couch-unknown').status, 1);
});
