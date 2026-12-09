#!/usr/bin/env node
import { auditFile, buildReport, checkReport, exportReport, fixFile, lintReport } from './lib/pipeline.mjs';
import { diagnostic, formatResult, loadRules, makeResult, ruleBlock } from './lib/rules.mjs';
import { doctor } from './lib/doctor.mjs';
import { DEFAULT_HOME, DEFAULT_SETTINGS, installHooks, uninstallHooks } from './lib/install.mjs';
import { freeze, initWorkspace } from './lib/workspace.mjs';

const USAGE = {
  init: { args: ['dir'], flags: [], options: ['--from'] },
  audit: { args: ['file'], flags: [] },
  freeze: { args: ['report.json'], flags: ['--reselect'] },
  lint: { args: ['report.json'], flags: [] },
  fix: { args: ['report.json'], flags: [] },
  build: { args: ['report.json'], flags: [] },
  check: { args: ['report.json'], flags: [] },
  export: { args: ['report.json'], flags: [] },
  explain: { args: ['RULE-ID'], flags: [] },
  install: { args: [], flags: [], options: ['--settings', '--home'] },
  uninstall: { args: [], flags: [], options: ['--settings'] },
  doctor: { args: [], flags: [], options: ['--settings'] },
};
const EXIT = { ok: 0, fail: 1, error: 2 };

const argv = process.argv.slice(2);
const json = argv.includes('--json');
const [command, ...rest] = argv.filter((a) => a !== '--json');
const usage = USAGE[command];
const options = {};
const flags = [];
const args = [];
for (let i = 0; i < rest.length; i++) {
  if (usage?.options?.includes(rest[i])) options[rest[i]] = rest[++i];
  else if (rest[i].startsWith('--')) flags.push(rest[i]);
  else args.push(rest[i]);
}

const fail = (message) => makeResult(command ?? '-', [diagnostic('INPUT', '-', { message })]);

async function run() {
  if (!usage) return fail(`unknown command "${command ?? ''}"; commands: ${Object.keys(USAGE).join(', ')}`);
  const unknown = flags.find((f) => !usage.flags.includes(f));
  const missingValue = Object.values(options).some((v) => v === undefined);
  if (args.length !== usage.args.length || unknown || missingValue) {
    const optional = [...usage.flags.map((f) => ` [${f}]`), ...(usage.options ?? []).map((o) => ` [${o} <path>]`)].join('');
    return fail(`usage: cli.mjs ${command}${usage.args.map((a) => ` <${a}>`).join('')}${optional} [--json]`);
  }
  switch (command) {
    case 'init':
      return makeResult('init', initWorkspace(args[0], { from: options['--from'] }).diagnostics);
    case 'audit':
      return auditFile(args[0]);
    case 'freeze':
      return freeze(args[0], { reselect: flags.includes('--reselect') });
    case 'lint':
      return lintReport(args[0]);
    case 'fix':
      return fixFile(args[0]);
    case 'build':
      return buildReport(args[0]);
    case 'check':
      return checkReport(args[0]);
    case 'export':
      return exportReport(args[0]);
    case 'install': {
      const done = installHooks({ settings: options['--settings'] ?? DEFAULT_SETTINGS, home: options['--home'] ?? DEFAULT_HOME });
      return json ? makeResult('install', []) : { text: `install: ok changed=${done.changed}` };
    }
    case 'uninstall': {
      const done = uninstallHooks({ settings: options['--settings'] ?? DEFAULT_SETTINGS });
      return json ? makeResult('uninstall', []) : { text: `uninstall: ok removed=${done.removed}` };
    }
    case 'doctor': {
      const report = await doctor({ settings: options['--settings'] ?? DEFAULT_SETTINGS });
      if (!json) return { text: [...report.lines, `doctor: ${report.ok ? 'ok' : 'FAIL'}`].join('\n'), exit: report.ok ? 0 : 2 };
      const missing = report.items.filter((i) => !i.ok && i.required).map((i) => diagnostic('INPUT', '-', { message: `${i.name} ${i.detail}`, field: i.name }));
      return makeResult('doctor', missing);
    }
    default: {
      const { rules, principles } = await loadRules();
      const rule = rules.find((r) => r.id === args[0]);
      if (!rule) return fail(`unknown rule ${args[0]}`);
      const block = ruleBlock(rule, principles);
      return json ? makeResult('explain', [diagnostic(rule.id, '-', { message: block, severity: 'warning' })]) : { text: block };
    }
  }
}

let result;
try {
  result = await run();
} catch (error) {
  result = fail(error.message);
}
if (result.text !== undefined) {
  process.stdout.write(`${result.text}\n`);
  process.exitCode = result.exit ?? 0;
} else {
  process.stdout.write(`${formatResult(result, { json })}\n`);
  process.exitCode = EXIT[result.status];
}
