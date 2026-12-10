import { readFileSync } from 'node:fs';

export function proseRules() {
  return JSON.parse(readFileSync(new URL('rules.json', import.meta.url), 'utf8')).rules;
}
