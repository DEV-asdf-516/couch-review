import { readFileSync } from 'node:fs';
import * as csstree from 'css-tree';

const PACKAGE = new URL('../../node_modules/@fontsource/noto-sans-kr/', import.meta.url);

function ranges(text) {
  return text.split(',').map((part) => {
    const [start, end] = part.trim().replace(/^U\+/i, '').split('-');
    return [parseInt(start, 16), parseInt(end ?? start, 16)];
  });
}

export function fontFaceCss(text, weights) {
  const points = [...new Set([...text].map((ch) => ch.codePointAt(0)))];
  const faces = [];
  const files = [];
  for (const weight of weights) {
    const ast = csstree.parse(readFileSync(new URL(`${weight}.css`, PACKAGE), 'utf8'));
    csstree.walk(ast, {
      visit: 'Atrule',
      enter(node) {
        if (node.name !== 'font-face') return;
        const decls = Object.fromEntries(node.block.children.toArray().map((d) => [d.property, csstree.generate(d.value)]));
        const covered = ranges(decls['unicode-range']);
        if (!points.some((p) => covered.some(([lo, hi]) => p >= lo && p <= hi))) return;
        const file = /url\(\s*["']?\.\/(files\/[^"')]+\.woff2)/.exec(decls.src)[1];
        const data = readFileSync(new URL(file, PACKAGE)).toString('base64');
        files.push(`@fontsource/noto-sans-kr/${file}`);
        faces.push(
          `@font-face{font-family:'Noto Sans KR';font-style:normal;font-display:block;font-weight:${weight} ${weight};src:url(data:font/woff2;base64,${data}) format('woff2');unicode-range:${decls['unicode-range']}}`,
        );
      },
    });
  }
  return { css: faces.join('\n'), files };
}
