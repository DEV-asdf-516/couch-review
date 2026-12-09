import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { loadRules, runExample } from '../scripts/lib/rules.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
const { rules, principles, profile } = await loadRules();

for (const rule of rules) {
  test(`${rule.id} examples`, async () => {
    assert.ok(rule.examples.fail.length > 0 && rule.examples.pass.length > 0);
    for (const example of rule.examples.fail) {
      const found = await runExample(rule.id, example);
      assert.ok(found.some((d) => d.ruleId === rule.id), `${JSON.stringify(example)} -> ${JSON.stringify(found)}`);
      assert.ok(found.every((d) => d.ruleId === rule.id));
    }
    for (const example of rule.examples.pass) {
      assert.deepEqual(await runExample(rule.id, example), []);
    }
  });
}

test('every rule has one of the eight principles', () => {
  assert.equal(principles.length, 8);
  const ids = new Set(principles.map((p) => p.id));
  for (const rule of rules) assert.ok(ids.has(rule.principle), rule.id);
});

test('profile required list equals the error rules', () => {
  const errors = rules.filter((r) => r.severity === 'error').map((r) => r.id);
  assert.deepEqual([...profile.required].sort(), errors.sort());
});

test('rules.md matches a fresh generation and an edited copy fails', () => {
  const script = join(root, 'scripts/rules-doc.mjs');
  assert.equal(spawnSync(process.execPath, [script, '--check']).status, 0);
  const copy = join(mkdtempSync(join(tmpdir(), 'couch-report-doc-')), 'rules.md');
  const lines = readFileSync(join(root, 'references/rules.md'), 'utf8').split('\n');
  const index = lines.findIndex((line) => line.startsWith('- purpose: '));
  lines[index] += ' edited';
  writeFileSync(copy, lines.join('\n'));
  const run = spawnSync(process.execPath, [script, '--check', copy], { encoding: 'utf8' });
  assert.equal(run.status, 1);
  assert.match(run.stdout, /differs/);
});
