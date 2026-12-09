import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const repo = join(root, '..');
const readJson = (path) => JSON.parse(readFileSync(join(root, path), 'utf8'));
const skillPath = join(root, 'SKILL.md');

function frontmatter(text) {
  const block = text.match(/^---\n([\s\S]*?)\n---\n/);
  assert.ok(block, 'SKILL.md starts with a frontmatter block');
  return Object.fromEntries(block[1].split('\n').map((line) => [line.slice(0, line.indexOf(':')), line.slice(line.indexOf(':') + 1).trim()]));
}

function strings(value) {
  if (typeof value === 'string') return [value];
  if (Array.isArray(value)) return value.flatMap(strings);
  if (value && typeof value === 'object') return Object.values(value).flatMap(strings);
  return [];
}

test('SKILL.md names couch-report, is not larger than couch-review and holds no rule text', () => {
  const skill = readFileSync(skillPath, 'utf8');
  const meta = frontmatter(skill);
  assert.equal(meta.name, 'couch-report');
  assert.equal(meta.trigger, '/couch-report');
  assert.ok(meta.description);
  assert.ok(statSync(skillPath).size <= statSync(join(repo, 'couch-review/SKILL.md')).size);
  const ruleTexts = readJson('rules/rules.json').rules.flatMap((rule) => [rule.purpose, rule.scope, ...rule.exclusions, ...[...rule.examples.fail, ...rule.examples.pass].flatMap((example) => strings(example.value))]);
  const leaked = ruleTexts.map((text) => text.trim()).filter((text) => text.length >= 6 && skill.includes(text));
  assert.deepEqual(leaked, []);
});

test('lint passes, dependencies are exact and locked, and couch-review is unchanged', () => {
  const lint = spawnSync('npm', ['run', 'lint'], { cwd: root, encoding: 'utf8' });
  assert.equal(lint.status, 0, lint.stdout + lint.stderr);
  const manifest = readJson('package.json');
  const lock = readJson('package-lock.json');
  for (const [name, version] of Object.entries(manifest.dependencies)) {
    assert.match(version, /^\d+\.\d+\.\d+$/, name);
    assert.equal(lock.packages[''].dependencies[name], version, name);
    assert.equal(lock.packages[`node_modules/${name}`].version, version, name);
  }
  const diff = spawnSync('git', ['diff', '--quiet', 'HEAD', '--', 'couch-review'], { cwd: repo });
  assert.equal(diff.status, 0, 'couch-review has changes against HEAD');
});
