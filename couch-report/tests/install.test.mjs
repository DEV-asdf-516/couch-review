import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const home = mkdtempSync(join(tmpdir(), 'couch-report-home-'));

function cli(args, env = {}) {
  const run = spawnSync(process.execPath, [join(root, 'scripts/cli.mjs'), ...args], { encoding: 'utf8', env: { ...process.env, COUCH_REPORT_HOME: home, ...env } });
  return { code: run.status, stdout: run.stdout };
}

const original = {
  model: 'synthetic-model',
  permissions: { allow: ['Read'] },
  hooks: {
    PreToolUse: [{ matcher: 'Bash', hooks: [{ type: 'command', command: 'node /opt/other-tool/check.mjs', timeout: 5 }] }],
    PostToolUse: [{ matcher: 'Write', hooks: [{ type: 'command', command: 'echo written' }] }],
  },
};
const couch = (hook) => hook.command.includes('/couch-report/hooks/');

test('install twice adds one couch-report entry per event and uninstall restores the settings', () => {
  const settings = join(mkdtempSync(join(tmpdir(), 'couch-report-settings-')), 'settings.json');
  writeFileSync(settings, JSON.stringify(original, null, 2));
  const hookHome = mkdtempSync(join(tmpdir(), 'couch-report-hook-home-'));
  assert.deepEqual(cli(['install', '--settings', settings, '--home', hookHome]), { code: 0, stdout: 'install: ok changed=3\n' });
  assert.deepEqual(cli(['install', '--settings', settings, '--home', hookHome]), { code: 0, stdout: 'install: ok changed=0\n' });
  const data = JSON.parse(readFileSync(settings, 'utf8'));
  for (const event of ['PreToolUse', 'PostToolUse', 'Stop']) {
    const entries = data.hooks[event].flatMap((group) => group.hooks).filter(couch);
    assert.equal(entries.length, 1, event);
    assert.ok(entries[0].command.startsWith(`COUCH_REPORT_HOME="${hookHome}" node "`), entries[0].command);
    assert.ok(entries[0].timeout > 0);
  }
  assert.match(data.hooks.PreToolUse.at(-1).matcher, /publish_files.*publish_version.*edit_version.*SendUserFile/);
  const without = structuredClone(data);
  for (const event of Object.keys(without.hooks)) {
    without.hooks[event] = without.hooks[event].filter((group) => !group.hooks.some(couch));
    if (!without.hooks[event].length) delete without.hooks[event];
  }
  assert.deepEqual(without, original);
  assert.deepEqual(cli(['uninstall', '--settings', settings]), { code: 0, stdout: 'uninstall: ok removed=3\n' });
  assert.deepEqual(JSON.parse(readFileSync(settings, 'utf8')), original);
});

test('doctor prints one line per item and exits 2 without the browser', () => {
  const settings = join(mkdtempSync(join(tmpdir(), 'couch-report-settings-')), 'settings.json');
  const run = cli(['doctor', '--settings', settings], { PLAYWRIGHT_BROWSERS_PATH: mkdtempSync(join(tmpdir(), 'couch-report-no-browser-')) });
  assert.equal(run.code, 2);
  const lines = run.stdout.trimEnd().split('\n');
  assert.ok(lines.some((line) => /^missing browser .*fix: /.test(line)), run.stdout);
  for (const item of ['node', 'dependency playwright-core', 'parser parse5', 'font', 'hooks', 'registry']) {
    assert.ok(lines.some((line) => new RegExp(`^(ok|missing) ${item} `).test(line)), item);
  }
  assert.equal(lines.at(-1), 'doctor: FAIL');
});
