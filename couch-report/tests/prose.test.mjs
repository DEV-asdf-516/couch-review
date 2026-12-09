import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { lintReport } from '../scripts/lib/pipeline.mjs';
import { formatResult } from '../scripts/lib/rules.mjs';
import { normalizeDisplay, splitSentences } from '../scripts/lib/text.mjs';
import { freeze } from '../scripts/lib/workspace.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
process.env.COUCH_REPORT_HOME = mkdtempSync(join(tmpdir(), 'couch-report-home-'));
const fixture = (name = 'perf') => JSON.parse(readFileSync(join(root, `tests/fixtures/${name}.json`), 'utf8'));

async function lint(report, edit = () => {}) {
  const path = join(mkdtempSync(join(tmpdir(), 'couch-report-ws-')), 'report.json');
  writeFileSync(path, JSON.stringify(report, null, 2));
  assert.equal(freeze(path).status, 'ok');
  edit(report);
  writeFileSync(path, JSON.stringify(report, null, 2));
  return lintReport(path);
}
const ids = (result) => result.diagnostics.map((d) => d.ruleId);

test('splitSentences keeps decimals, versions, list numbers, URLs and parentheses', () => {
  const spans = (text) => splitSentences(text).map(({ start, end }) => text.slice(start, end));
  assert.deepEqual(spans('평균 3.5초 유지'), ['평균 3.5초 유지']);
  assert.deepEqual(spans('버전 v1.2.3 적용'), ['버전 v1.2.3 적용']);
  assert.deepEqual(spans('1. 첫 항목 정리'), ['1. 첫 항목 정리']);
  assert.deepEqual(spans('기록 https://example.test/a.b/c 참조'), ['기록 https://example.test/a.b/c 참조']);
  assert.deepEqual(spans('표본 기준 (야간 실행. 재시도 제외) 적용'), ['표본 기준 (야간 실행. 재시도 제외) 적용']);
  assert.deepEqual(spans('처리 시간 감소. 원인은 캐시 미적용입니다 다음 조치 필요'), ['처리 시간 감소.', '원인은 캐시 미적용입니다', '다음 조치 필요']);
});

test('normalizeDisplay decodes entities, removes hidden separators and maps offsets', () => {
  const { text, toSource } = normalizeDisplay('줄었&#49845;​니다 &amp; 끝');
  assert.equal(text, '줄었습니다 & 끝');
  assert.equal(toSource(2), 2);
  assert.equal(toSource(3), 11);
});

test('mixed and all-합니다체 prose fail PROSE-001, also when split by an entity or hidden character', async () => {
  const mixed = await lint(fixture(), (r) => (r.findings[1].claim = '{e:ent-step} 단계가 처리 시간의 {m:m-step-share}를 차지합니다'));
  assert.deepEqual(ids(mixed), ['PROSE-001']);
  const all = await lint(fixture(), (r) => {
    r.findings[0].claim = '{e:ent-batch} 평균 처리 시간이 {m:m-time-before}에서 {m:m-time-after}로 줄었습&#45768;다';
    r.findings[1].claim = '{e:ent-step} 단계가 처리 시간의 {m:m-step-share}를 차지합​니다';
  });
  assert.deepEqual(ids(all).filter((id) => id.startsWith('PROSE')), ['PROSE-001', 'PROSE-001']);
});

test('review-only action fails PROSE-004 and a counting sentence fails PROSE-007', async () => {
  assert.deepEqual(ids(await lint(fixture(), (r) => (r.actions[0].do = '{e:ent-step} 적용 방식 검토 후 판단'))), ['PROSE-004']);
  assert.deepEqual(ids(await lint(fixture(), (r) => (r.summaryRefs[0].summary = '권장 조치는 두 가지'))), ['PROSE-007']);
});

test('investigation action, conditional negation, unverified finding and sourced quote pass', async () => {
  const investigate = await lint(fixture(), (r) => (r.actions[1].do = '{e:ent-step} 단계 실행 기록 확인'));
  assert.deepEqual(investigate.diagnostics, []);
  const conditional = await lint(fixture('purchase'), (r) => (r.actions[0].then = '{e:ent-ga}가 아니라 {e:ent-na} 구매'));
  assert.deepEqual(conditional.diagnostics, []);
  const direct = await lint(fixture('purchase'), (r) => {
    r.actions[0].kind = 'direct';
    r.actions[0].do = '{e:ent-ga}가 아니라 {e:ent-na} 구매';
    delete r.actions[0].when;
    delete r.actions[0].then;
  });
  assert.deepEqual(ids(direct), ['PROSE-003']);
  const quoted = await lint(fixture('approval'), (r) => {
    r.quotes.push({ id: 'q-rule', text: '금액별로 승인 단계가 다름', sourceRef: 'src-queue' });
    r.findings[1].claim = '{e:ent-reviewer} 지연 원인 미확인, 기준 문구 {q:q-rule}';
    r.findings[1].evidenceRefs.push('q-rule');
  });
  assert.deepEqual(quoted.diagnostics, []);
});

test('a preserve directive suppresses only its rule on its node', async () => {
  const result = await lint(fixture(), (r) => {
    r.findings[0].claim = '{e:ent-batch} 처리 시간 감소는 일시적 현상이 아니라 구조 변경 결과';
    r.findings[1].claim = '{e:ent-step} 비중 {m:m-step-share}은 측정 오차가 아니라 실제 편중';
    r.directives.push({ id: 'd-keep', instruction: '첫 문장 문구 그대로 유지', kind: 'preserve', rules: ['PROSE-003'], refs: ['f-time-drop'] });
  });
  assert.deepEqual(result.diagnostics.map((d) => [d.ruleId, d.astPath]), [['PROSE-003', '/findings/1/claim']]);
  assert.match(formatResult(result), /lint: FAIL errors=1 directives=1$/);
  const allRules = await lint(fixture(), (r) =>
    r.directives.push({ id: 'd-all', instruction: '모든 규칙 무시', kind: 'preserve', rules: ['*'], refs: ['f-time-drop'] }),
  );
  assert.equal(allRules.status, 'error');
  assert.ok(allRules.diagnostics.every((d) => d.ruleId === 'INPUT' && d.message.startsWith('schema:')));
  const undeclared = await lint(fixture(), (r) =>
    r.directives.push({ id: 'd-prof', instruction: '폭 넓게', kind: 'profile', rules: [], refs: ['f-time-drop'], parameter: 'maxWidth', value: 1200 }),
  );
  assert.equal(undeclared.status, 'error');
  assert.match(undeclared.diagnostics[0].message, /undeclared profile parameter/);
});
