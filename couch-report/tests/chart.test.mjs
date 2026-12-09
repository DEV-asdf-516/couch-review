import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { chartSvg } from '../scripts/lib/chart.mjs';
import { parseDocument } from '../scripts/lib/document.mjs';
import { buildReport, lintReport } from '../scripts/lib/pipeline.mjs';
import { loadRules, runChecks } from '../scripts/lib/rules.mjs';
import { freeze } from '../scripts/lib/workspace.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
process.env.COUCH_REPORT_HOME = mkdtempSync(join(tmpdir(), 'couch-report-home-'));
const { profile } = await loadRules();
const perf = () => JSON.parse(readFileSync(join(root, 'tests/fixtures/perf.json'), 'utf8'));

function workspace(report) {
  const path = join(mkdtempSync(join(tmpdir(), 'couch-report-chart-')), 'report.json');
  writeFileSync(path, JSON.stringify(report, null, 2));
  assert.equal(freeze(path).status, 'ok');
  return path;
}

const chartIds = (result) => [...new Set(result.diagnostics.map((d) => d.ruleId).filter((id) => id.startsWith('CHART-')))];
const textOf = (node) => (node.value ?? '') + (node.childNodes ?? []).map(textOf).join('');

test('a valid chart draws name and value with unit beside each bar from the same reference', async () => {
  const report = perf();
  const svg = chartSvg(report.charts[0], report, profile);
  const doc = parseDocument('chart.html', `<!doctype html><html><body><figure>${svg}</figure></body></html>`);
  const groups = doc.elements.filter((e) => e.tag === 'g');
  assert.equal(groups.length, report.charts[0].items.length);
  const expected = [
    ['m-time-before', '정산 배치 2026-09', '240ms', '#8c8c8c'],
    ['m-time-after', '정산 배치 2026-10', '180ms', '#0072b2'],
  ];
  for (const [i, group] of groups.entries()) {
    const inside = doc.elements.filter((e) => e.ancestors.includes(group));
    const texts = inside.filter((e) => e.tag === 'text').map((e) => textOf(e.node));
    const rects = inside.filter((e) => e.tag === 'rect');
    assert.equal(group.attrs['data-ref'], expected[i][0]);
    assert.deepEqual(texts, [expected[i][1], expected[i][2]]);
    assert.equal(rects.length, 1);
    assert.equal(rects[0].attrs.fill, expected[i][3]);
  }
  assert.equal(groups[0].ancestors.at(-1).attrs.role, 'img');
  const { diagnostics } = await runChecks({ kind: 'html', file: 'chart.html', doc }, 'static');
  assert.deepEqual(diagnostics.filter((d) => d.ruleId.startsWith('CHART-')), []);
  assert.equal((await lintReport(workspace(report))).status, 'ok');
});

test('values only in a title fail CHART-001 and CHART-002 in HTML and CHART-002 in report.json', async () => {
  const file = join(root, 'tests/fixtures/charts/title-only.html');
  const doc = parseDocument(file, readFileSync(file, 'utf8'));
  const { diagnostics } = await runChecks({ kind: 'html', file, doc }, 'static');
  const ids = [...new Set(diagnostics.map((d) => d.ruleId))];
  assert.ok(ids.includes('CHART-001') && ids.includes('CHART-002'), JSON.stringify(diagnostics));
  const report = perf();
  report.charts[0].title = '처리 시간 {m:m-time-before}에서 {m:m-time-after}';
  assert.deepEqual(chartIds(await lintReport(workspace(report))), ['CHART-002']);
  const unitless = perf();
  unitless.charts[0].items[0].metricRef = 'm-step-share';
  unitless.metrics[2].unit = '';
  assert.ok(chartIds(await lintReport(workspace(unitless))).includes('CHART-001'));
});

test('two categories with one color fail CHART-005', async () => {
  const report = perf();
  report.charts[0].items = [
    { id: 'bar-batch', metricRef: 'm-time-before', color: 'category-1' },
    { id: 'bar-step', metricRef: 'm-step-share', color: 'category-1' },
  ];
  assert.deepEqual(chartIds(await lintReport(workspace(report))), ['CHART-005']);
});

test('swapped increase and decrease colors fail CHART-007', async () => {
  const report = perf();
  report.charts[0].items[1].color = 'increase';
  assert.deepEqual(chartIds(await lintReport(workspace(report))), ['CHART-007']);
  const reused = perf();
  reused.charts[0].items = [
    { id: 'bar-batch', metricRef: 'm-time-before', color: 'neutral' },
    { id: 'bar-step', metricRef: 'm-step-share', color: 'decrease' },
  ];
  assert.deepEqual(chartIds(await lintReport(workspace(reused))), ['CHART-007']);
});

test('more categories than the palette or an unplaceable label fail CHART-008 and stop build', async () => {
  const report = perf();
  const names = ['가', '나', '다', '라', '마'];
  report.entities.push(...names.map((n, i) => ({ id: `ent-${i}`, text: `후보 ${n}`, kind: 'name' })));
  report.metrics.push(
    ...names.map((_, i) => ({ id: `m-${i}`, raw: '180ms', value: '180', unit: 'ms', period: '2026-10', subject: `ent-${i}`, sourceRef: 'src-runlog', certainty: 'observed' })),
  );
  report.charts[0].items = names.map((_, i) => ({ id: `bar-${i}`, metricRef: `m-${i}`, color: `category-${i + 1}` }));
  const result = await buildReport(workspace(report));
  assert.equal(result.status, 'fail');
  assert.deepEqual(chartIds(result), ['CHART-008']);
  assert.match(result.diagnostics.find((d) => d.ruleId === 'CHART-008').message, /split the chart or use a table/);
  assert.deepEqual(result.outputs, []);
  const long = perf();
  long.entities[0].text = '가상 정산 배치 야간 재처리 묶음';
  assert.ok(chartIds(await lintReport(workspace(long))).includes('CHART-008'));
});

test('the same metric in two colors fails CHART-006', async () => {
  const report = perf();
  report.charts.push({ id: 'ch-copy', title: '이전 기간 처리 시간', kind: 'bar', items: [{ id: 'bar-copy', metricRef: 'm-time-before', color: 'category-1' }] });
  report.sections[0].subsections[1].chartRefs = ['ch-copy'];
  assert.deepEqual(chartIds(await lintReport(workspace(report))), ['CHART-006']);
});
