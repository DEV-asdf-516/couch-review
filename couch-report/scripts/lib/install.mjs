import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { writeJsonAtomic } from './workspace.mjs';

const PACKAGE = realpathSync(fileURLToPath(new URL('../../', import.meta.url)));
export const HOOK_MARKER = '/couch-report/hooks/';
export const DEFAULT_SETTINGS = join(homedir(), '.claude', 'settings.json');
export const DEFAULT_HOME = join(homedir(), '.claude', 'couch-report');
export const HOOK_EVENTS = {
  PreToolUse: {
    matcher: 'mcp__claude-artifacts__publish_files|mcp__claude-artifacts__publish_version|mcp__claude-artifacts__edit_version|SendUserFile',
    timeout: 30,
    file: 'pre-tool-use',
  },
  PostToolUse: { matcher: 'Write|Edit|MultiEdit|mcp__claude-artifacts__publish_files|mcp__claude-artifacts__publish_version', timeout: 10, file: 'post-tool-use' },
  Stop: { timeout: 30, file: 'stop' },
};

const readSettings = (settings) => (existsSync(settings) ? JSON.parse(readFileSync(settings, 'utf8')) : {});
export const isCouchHook = (hook) => typeof hook?.command === 'string' && hook.command.includes(HOOK_MARKER);

export function installHooks({ settings = DEFAULT_SETTINGS, home = DEFAULT_HOME }) {
  const data = readSettings(settings);
  let changed = 0;
  for (const [event, spec] of Object.entries(HOOK_EVENTS)) {
    const groups = data.hooks?.[event] ?? [];
    if (groups.some((group) => group.hooks?.some(isCouchHook))) continue;
    const node = `node "${join(PACKAGE, 'hooks', `${spec.file}.mjs`)}"`;
    const command = home === DEFAULT_HOME ? node : `COUCH_REPORT_HOME="${home.replace(/[\\$`"]/g, '\\$&')}" ${node}`;
    data.hooks ??= {};
    data.hooks[event] = [...groups, { ...(spec.matcher ? { matcher: spec.matcher } : {}), hooks: [{ type: 'command', command, timeout: spec.timeout }] }];
    changed++;
  }
  if (changed) writeJsonAtomic(settings, data);
  return { changed };
}

export function uninstallHooks({ settings = DEFAULT_SETTINGS }) {
  const data = readSettings(settings);
  let removed = 0;
  for (const [event, groups] of Object.entries(data.hooks ?? {})) {
    const kept = groups
      .map((group) => {
        const hooks = (group.hooks ?? []).filter((hook) => !isCouchHook(hook));
        removed += (group.hooks ?? []).length - hooks.length;
        return { ...group, hooks };
      })
      .filter((group, i) => group.hooks.length || !groups[i].hooks?.some(isCouchHook));
    if (kept.length) data.hooks[event] = kept;
    else delete data.hooks[event];
  }
  if (data.hooks && !Object.keys(data.hooks).length) delete data.hooks;
  if (removed) writeJsonAtomic(settings, data);
  return { removed };
}
