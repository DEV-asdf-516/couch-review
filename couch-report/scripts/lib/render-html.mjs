import { readFileSync } from 'node:fs';
import { chartSvg, escapeXml } from './chart.mjs';
import { evaluateCalculation } from './data.mjs';
import { emphasis as documentEmphasis } from './design.mjs';
import { fontFaceCss } from './fonts.mjs';
import { parseSentence, projectSentence } from './report.mjs';

const asset = (name) => readFileSync(new URL(`../../assets/${name}`, import.meta.url), 'utf8');
const { version } = JSON.parse(readFileSync(new URL('../../package.json', import.meta.url), 'utf8'));

export const ACTION_EXTRA = [
  ['target', '확인 대상'],
  ['obtains', '얻는 정보'],
  ['decides', '결정 사항'],
  ['when', '적용 조건'],
  ['then', '실행'],
];

export const effectLabel = (action) => (action.effect.kind === 'money' ? '예상 절감' : '예상 효과');

export function reportOutline(report) {
  const homes = new Map();
  const sections = report.sections.map((section, i) => ({
    section,
    number: `${i + 1}`,
    anchor: `s${i + 1}`,
    subsections: section.subsections.map((sub, j) => {
      const home = { sub, number: `${i + 1}-${j + 1}`, anchor: `s${i + 1}-${j + 1}` };
      if (sub.actionRef !== undefined) homes.set(sub.actionRef, home);
      return home;
    }),
  }));
  const sourcesNumber = `${report.sections.length + 1}`;
  return { sections, homes, sources: { number: sourcesNumber, anchor: `s${sourcesNumber}` } };
}

export function sentenceSegments(text, report) {
  const shown = (id) => evaluateCalculation(report, id).shown;
  const byId = (collection, id) => report[collection].find((item) => item.id === id);
  return projectSentence(parseSentence(text), report, shown).map((segment) => {
    switch (segment.kind) {
      case 'metric':
        return { ...segment, key: byId('metrics', segment.id).key === true };
      case 'calculation':
        return { ...segment, key: byId('calculations', segment.id).key === true };
      case 'entity':
        return { ...segment, code: byId('entities', segment.id).kind === 'identifier' };
      case 'link': {
        const source = byId('sources', segment.id);
        return { ...segment, href: source.url ?? source.file };
      }
      case 'quote':
        return { ...segment, text: byId('quotes', segment.id).text };
      default:
        return segment;
    }
  });
}

export function summaryText(item, report) {
  if (item.summary !== undefined) return item.summary;
  const finding = report.findings.find((f) => f.id === item.ref);
  if (finding) return finding.claim;
  const metric = report.metrics.find((m) => m.id === item.ref);
  return `{e:${metric.subject}} {m:${metric.id}}`;
}

export function emphasis(context, rule) {
  if (context.doc) return documentEmphasis(context, rule);
  const { report } = context;
  const metric = new RegExp(rule.patterns.metric, 'u');
  const found = [];
  report.metrics.forEach((m, i) => {
    if (m.key && !metric.test(m.raw.trim())) {
      found.push({ pointer: `/metrics/${i}/raw`, message: `key metric ${m.id} "${m.raw}" is more than a number and its unit`, field: 'key' });
    }
  });
  if (![...report.metrics, ...report.calculations].some((x) => x.key)) {
    found.push({ pointer: '/metrics', message: 'no metric or calculation is marked key; mark the values the reader must see first', field: 'key' });
  }
  return found;
}

const esc = escapeXml;

function inline(text, report, { bold = true } = {}) {
  return sentenceSegments(text, report)
    .map((s) => {
      if (s.kind === 'metric' || s.kind === 'calculation') return bold && s.key ? `<strong>${esc(s.text)}</strong>` : esc(s.text);
      if (s.kind === 'entity') return s.code ? `<code>${esc(s.text)}</code>` : esc(s.text);
      if (s.kind === 'link') return `<a href="${esc(s.href)}">${esc(s.text)}</a>`;
      if (s.kind === 'quote') return `<q>${esc(s.text)}</q>`;
      return esc(s.text);
    })
    .join('');
}

const link = (home) => `<a href="#${home.anchor}">${esc(`${home.number}. ${home.sub.title}`)}</a>`;
const list = (items) => (items.length ? `<ul>${items.map((item) => `<li>${item}</li>`).join('')}</ul>` : '');

function table(t, report) {
  const head = t.columns.map((c) => `<th>${esc(c.label)}</th>`).join('');
  const rows = t.rows.map(
    (row) => `<tr>${row.cells.map((cell, k) => `<td${t.columns[k]?.kind === 'metric' ? ' class="num"' : ''}>${inline(cell, report, { bold: false })}</td>`).join('')}</tr>`,
  );
  return `<div class="table-wrap"><table><caption>${esc(t.title)}</caption><thead><tr>${head}</tr></thead><tbody>${rows.join('')}</tbody></table></div>`;
}

function actionList(action, report) {
  const lines = [action.do, ...ACTION_EXTRA.filter(([key]) => action[key] !== undefined).map(([key, label]) => `${label}: ${action[key]}`)];
  const fields = [
    ['조치', lines.map((line) => inline(line, report)).join('<br>')],
    [effectLabel(action), inline(action.effect.sentence, report)],
    ...(action.conditions.length ? [['산정 조건', list(action.conditions.map((c) => inline(c, report)))]] : []),
    ['현황', inline(action.status, report)],
  ];
  return `<dl>${fields.map(([label, value]) => `<dt>${label}</dt><dd>${value}</dd>`).join('')}</dl>`;
}

function body(report, profile) {
  const { sections, homes, sources } = reportOutline(report);
  const find = (collection, id) => report[collection].find((item) => item.id === id);
  const out = [`<h1>${esc(report.document.name)}</h1>`];
  if (report.document.meta.length) out.push(`<p class="meta">${report.document.meta.map((m) => esc(`${m.label}: ${m.value}`)).join(' · ')}</p>`);
  out.push('<h3>요약</h3>', list(report.summaryRefs.map((item) => inline(summaryText(item, report), report))));
  out.push(
    '<h3>권장 조치안</h3>',
    `<ol>${report.recommendationRefs
      .map((id) => {
        const action = find('actions', id);
        return `<li>${esc(action.title)} → 상세: ${link(homes.get(id))}<br>${effectLabel(action)}: ${inline(action.effect.sentence, report)}</li>`;
      })
      .join('')}</ol>`,
  );
  for (const { section, number, anchor, subsections } of sections) {
    out.push(`<h2 id="${anchor}">${esc(`${number}. ${section.title}`)}</h2>`);
    for (const home of subsections) {
      const { sub } = home;
      out.push(`<h3 id="${home.anchor}">${esc(`${home.number}. ${sub.title}`)}</h3>`);
      const findings = sub.findingRefs.map((id) => {
        const f = find('findings', id);
        return [`${inline(f.claim, report)} → 대응: ${link(homes.get(f.actionRefs[0]))}`, ...f.conditions.map((c) => inline(c, report))].join('<br>');
      });
      out.push(list(findings));
      for (const id of sub.tableRefs ?? []) out.push(table(find('tables', id), report));
      for (const id of sub.chartRefs ?? []) {
        const chart = find('charts', id);
        out.push(`<figure><figcaption>${esc(chart.title)}</figcaption>${chartSvg(chart, report, profile)}</figure>`);
      }
      if (sub.actionRef !== undefined) out.push(actionList(find('actions', sub.actionRef), report));
    }
  }
  if (report.sources.length) {
    out.push(`<h2 id="${sources.anchor}">${sources.number}. 출처</h2>`);
    out.push(
      list(
        report.sources.map((s) => {
          const detail = [s.locator, s.version].filter(Boolean).join(', ');
          return `<a href="${esc(s.url ?? s.file)}">${esc(s.title)}</a>${detail ? `, ${esc(detail)}` : ''}`;
        }),
      ),
    );
  }
  return out.filter(Boolean).join('\n');
}

function tokenCss(profile, dark) {
  const { size, space, themes, chart } = profile.tokens;
  const colors = (theme) => `--bg: ${theme.background}; --ink: ${theme.ink}; --muted: ${theme.muted}; --rule: ${theme.rule};`;
  const root = [
    `:root { ${colors(themes.light)}`,
    `--max-width: ${space.maxWidth}; --side-padding: ${space.sidePadding}; --block-space: ${space.block}; --section-space: ${space.section}; --cell-padding: ${space.cell};`,
    `--size-body: ${size.body}; --line-height: ${size.lineHeight}; --size-h1: ${size.h1}; --size-h2: ${size.h2}; --size-h3: ${size.h3}; --size-meta: ${size.meta}; --size-key: ${size.key}; --key-weight: ${size.keyWeight};`,
    `--chart-max-width: ${chart.maxDisplayWidth}; }`,
  ].join('\n');
  if (!dark) return root;
  return `${root}\n:root[data-theme="dark"] { ${colors(themes.dark)} }\n@media (prefers-color-scheme: dark) { :root:not([data-theme="light"]) { ${colors(themes.dark)} } }`;
}

export function renderHtml(report, profile) {
  const { name, lang, output } = report.document;
  const markup = body(report, profile);
  const artifact = output.target === 'artifact';
  const fill = {
    lang,
    theme: output.theme === 'dark' ? ' data-theme="dark"' : '',
    generator: `couch-report ${version}`,
    search: artifact ? `<meta name="claude:search" content="${esc(`${name}. couch-report 보고서`)}">\n` : '',
    title: esc(name),
    fonts: fontFaceCss(`${name}\n${markup}`, profile.tokens.font.weights).css,
    tokens: tokenCss(profile, output.theme === 'dark' || artifact),
    css: asset('report.css').trimEnd(),
    body: markup,
  };
  return asset('template.html').replace(/\{\{(\w+)\}\}/g, (_, key) => fill[key]);
}
