const NAMED = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00A0', middot: '\u00B7', hellip: '\u2026', ndash: '\u2013', mdash: '\u2014', rarr: '\u2192' };
const HIDDEN = /[\u00AD\u180E\u200B-\u200F\u2060-\u2064\uFEFF]/u;
const ENTITY = /&(?:#(\d+)|#[xX]([0-9a-fA-F]+)|([A-Za-z]+));/y;
const KOREAN_END = /(?:니다|니까|십시오|어요|아요|에요|예요|해요|네요|군요|[이한된있없했됐었았였]다|(?:했|되었|하였|됐|였)음)$/u;
const OPEN = '([（{［';
const CLOSE = ')]）}］';

export function normalizeDisplay(raw) {
  const chars = [];
  const sources = [];
  for (let i = 0; i < raw.length; ) {
    ENTITY.lastIndex = i;
    const entity = raw[i] === '&' ? ENTITY.exec(raw) : null;
    const decoded = entity && (entity[3] ? NAMED[entity[3]] : String.fromCodePoint(parseInt(entity[1] ?? entity[2], entity[1] ? 10 : 16)));
    if (decoded !== undefined && decoded !== null) {
      for (const ch of decoded) {
        if (HIDDEN.test(ch)) continue;
        chars.push(ch === '\u00A0' ? ' ' : ch);
        sources.push(i);
      }
      i = ENTITY.lastIndex;
      continue;
    }
    const ch = String.fromCodePoint(raw.codePointAt(i));
    if (!HIDDEN.test(ch)) {
      chars.push(ch === '\u00A0' ? ' ' : ch);
      sources.push(i);
    }
    i += ch.length;
  }
  let text = '';
  const map = [];
  const graphemes = new Intl.Segmenter('ko', { granularity: 'grapheme' }).segment(chars.join(''));
  const startOf = [];
  chars.reduce((offset, ch, k) => {
    startOf[offset] = sources[k];
    return offset + ch.length;
  }, 0);
  for (const { segment, index } of graphemes) {
    const normalized = segment.normalize('NFC');
    for (let k = 0; k < normalized.length; k++) map.push(startOf[index]);
    text += normalized;
  }
  return { text, toSource: (offset) => (offset >= map.length ? raw.length : map[offset]) };
}

export function splitSentences(text) {
  const sentences = [];
  let start = 0;
  let depth = 0;
  const push = (end) => {
    const slice = text.slice(start, end);
    const lead = slice.length - slice.trimStart().length;
    if (slice.trim()) sentences.push({ start: start + lead, end: start + slice.trimEnd().length });
    start = end;
  };
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (OPEN.includes(ch)) depth++;
    else if (CLOSE.includes(ch)) depth = Math.max(0, depth - 1);
    if (depth > 0) continue;
    const atBreak = i + 1 >= text.length || /\s/u.test(text[i + 1]);
    if (!atBreak) continue;
    if ('.?!。'.includes(ch)) {
      const before = text.slice(start, i).trim();
      if (ch === '.' && /^\p{Nd}+(?:-\p{Nd}+)?$/u.test(before)) continue;
      push(i + 1);
    } else if (KOREAN_END.test(text.slice(start, i + 1))) {
      push(i + 1);
    }
  }
  push(text.length);
  return sentences;
}
