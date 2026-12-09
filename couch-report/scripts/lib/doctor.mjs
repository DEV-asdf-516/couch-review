import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { HOOK_EVENTS, isCouchHook } from './install.mjs';
import { couchHome, readRegistry } from './workspace.mjs';

const PACKAGE = fileURLToPath(new URL('../../', import.meta.url));
const readJson = (path) => JSON.parse(readFileSync(path, 'utf8'));
const PARSERS = ['parse5', 'mdast-util-from-markdown', 'mdast-util-gfm-table', 'micromark-extension-gfm-table', 'css-tree', 'ajv/dist/2020.js'];

export async function doctor({ settings }) {
  const manifest = readJson(join(PACKAGE, 'package.json'));
  const lock = readJson(join(PACKAGE, 'package-lock.json'));
  const items = [];
  const item = (ok, name, detail, fix, required = true) => items.push({ ok, name, detail: ok ? detail : `${detail}; fix: ${fix}`, required });
  const cli = `node ${join(PACKAGE, 'scripts/cli.mjs')}`;

  const major = Number(process.versions.node.split('.')[0]);
  const minimum = Number(/\d+/.exec(manifest.engines.node)[0]);
  item(major >= minimum, 'node', `${process.versions.node} (engines ${manifest.engines.node})`, `install Node.js ${manifest.engines.node}`);

  for (const [name, pinned] of Object.entries(manifest.dependencies)) {
    const installedPath = join(PACKAGE, 'node_modules', name, 'package.json');
    const installed = existsSync(installedPath) ? readJson(installedPath).version : 'absent';
    const locked = lock.packages[`node_modules/${name}`]?.version;
    item(installed === pinned && locked === pinned, `dependency ${name}`, `${installed} (lock ${locked}, pinned ${pinned})`, `npm --prefix ${PACKAGE} ci`);
  }

  for (const parser of PARSERS) {
    let loaded = true;
    try {
      await import(parser);
    } catch {
      loaded = false;
    }
    item(loaded, `parser ${parser}`, loaded ? 'loads' : 'does not load', `npm --prefix ${PACKAGE} ci`);
  }

  const { chromium } = await import('playwright-core');
  const shellDir = chromium.executablePath().replace(/chromium-(\d+)[\\/].*$/, 'chromium_headless_shell-$1');
  const browser = (existsSync(shellDir) ? readdirSync(shellDir) : [])
    .flatMap((platform) => ['chrome-headless-shell', 'chrome-headless-shell.exe'].map((exe) => join(shellDir, platform, exe)))
    .find(existsSync);
  item(Boolean(browser), 'browser', browser ?? `no pinned Chromium headless shell under ${process.env.PLAYWRIGHT_BROWSERS_PATH ?? 'the Playwright cache'}`, `node ${join(PACKAGE, 'node_modules/playwright-core/cli.js')} install chromium-headless-shell`);

  const fontDir = join(PACKAGE, 'node_modules/@fontsource/noto-sans-kr');
  const fontVersion = existsSync(join(fontDir, 'package.json')) ? readJson(join(fontDir, 'package.json')).version : 'absent';
  const license = existsSync(join(fontDir, 'LICENSE')) && existsSync(join(PACKAGE, 'assets/fonts/OFL.txt'));
  item(fontVersion === manifest.dependencies['@fontsource/noto-sans-kr'] && license, 'font', `@fontsource/noto-sans-kr ${fontVersion}, license ${license ? 'OFL-1.1 present' : 'missing'}`, `npm --prefix ${PACKAGE} ci`);

  const data = existsSync(settings) ? readJson(settings) : {};
  const missingEvents = Object.keys(HOOK_EVENTS).filter((event) => !(data.hooks?.[event] ?? []).some((group) => group.hooks?.some(isCouchHook)));
  item(!missingEvents.length, 'hooks', missingEvents.length ? `not registered for ${missingEvents.join(', ')} in ${settings}; deliver only files exported to out/` : `registered in ${settings}`, `${cli} install --settings ${settings}`, false);

  let registry = true;
  try {
    readRegistry();
  } catch {
    registry = false;
  }
  item(registry, 'registry', `${join(couchHome(), 'registry.json')} ${registry ? 'readable' : 'unreadable'}`, `move the broken registry.json aside and run ${cli} init again`);

  return { lines: items.map((i) => `${i.ok ? 'ok' : 'missing'} ${i.name} ${i.detail}`), ok: items.every((i) => i.ok || !i.required), items };
}
