import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { commentsScript } from '../../couch-comments/load.mjs';

export function pageShell() {
  return readFileSync(new URL('template.html', import.meta.url), 'utf8')
    .replace('/*__COMMENTS__*/', () => commentsScript());
}

export function pageHash() {
  return createHash('sha1').update(pageShell()).digest('hex');
}
