import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';
import { launchBrowserSession } from '../helpers/browser.mjs';
import {
  WORKSPACE_ROOT,
  assertR5Neutral,
  generateSyntheticDialogs,
} from '../helpers/fixtures.mjs';
import { runWorkspaceCommand } from '../helpers/proc_proxy.mjs';
import { injectTauriMock } from '../helpers/tauri_mock.mjs';

export const SUITE_CASES = Object.freeze([
  {
    id: 'T1-F13-01',
    tier: 1,
    feature: 'F13',
    description: 'Simplified Chinese neutral UI copy across M5 components and rendered DOM passes R5 audit',
  },
  {
    id: 'T1-F13-02',
    tier: 1,
    feature: 'F13',
    description: 'Rendered macOS HIG three-column layout hydrates via scan_local_clients without M1 placeholder',
  },
  {
    id: 'T1-F13-03',
    tier: 1,
    feature: 'F13',
    description: 'Light and dark theme tokens and live theme rendering meet WCAG contrast',
  },
  {
    id: 'T1-F13-04',
    tier: 1,
    feature: 'F13',
    description: 'IPC contract alignment across src/types/ipc.ts, src/lib/tauri.ts, models.rs, error.rs, and commands.rs',
  },
  {
    id: 'T1-F13-05',
    tier: 1,
    feature: 'F13',
    description: 'Simplified Chinese neutral README.md and pnpm build dist/ emission',
  },
]);

const M5_UI_FILES = [
  'src/App.tsx',
  'src/lib/tauri.ts',
  'src/stores/appStore.ts',
  'src/components/Sidebar.tsx',
  'src/components/DialogListPane.tsx',
  'src/components/ExportInspector.tsx',
  'src/components/HistoryView.tsx',
  'src/components/ClientSettingsModal.tsx',
  'src/components/PasscodeModal.tsx',
];

function readWorkspaceFile(relPath) {
  const full = path.join(WORKSPACE_ROOT, relPath);
  if (!fs.existsSync(full)) {
    throw new Error(`Missing product file: ${relPath} (expected at ${full})`);
  }
  return fs.readFileSync(full, 'utf8');
}

function assertM5UiReady() {
  for (const relPath of M5_UI_FILES) {
    readWorkspaceFile(relPath);
  }
  const appSrc = readWorkspaceFile('src/App.tsx');
  assert(
    !appSrc.includes('基础框架已就绪'),
    'src/App.tsx still contains M1 placeholder "基础框架已就绪"',
  );
}

function walkSourceFiles(dir) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...walkSourceFiles(full));
    } else if (entry.isFile() && /\.(ts|tsx|css|html)$/i.test(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

async function withBuiltViteApp({ viewport = { width: 1440, height: 900 }, colorScheme = 'light', mockState = {} }, fn) {
  const build = runWorkspaceCommand('pnpm', ['build'], { cwd: WORKSPACE_ROOT });
  assert.equal(build.status, 0, `pnpm build failed:\n${build.stdout}\n${build.stderr}`);
  assert(
    fs.existsSync(path.join(WORKSPACE_ROOT, 'dist', 'index.html')),
    'pnpm build must emit dist/index.html',
  );

  const viteEntry = path.join(WORKSPACE_ROOT, 'node_modules', 'vite', 'dist', 'node', 'index.js');
  if (!fs.existsSync(viteEntry)) {
    throw new Error(`Missing vite runtime at ${viteEntry}`);
  }
  const { preview } = await import(pathToFileURL(viteEntry).href);
  const server = await preview({
    root: WORKSPACE_ROOT,
    preview: {
      host: '127.0.0.1',
      port: 0,
      strictPort: false,
      open: false,
    },
    logLevel: 'silent',
  });

  let session = null;
  try {
    const addr = server.httpServer.address();
    assert(addr && typeof addr === 'object' && addr.port, 'Vite preview must bind ephemeral port');
    const url = `http://127.0.0.1:${addr.port}/`;
    session = await launchBrowserSession({ viewport, colorScheme });
    await injectTauriMock(session.page, mockState);
    await session.page.addInitScript({
      content: `(() => {
        const prev = window.__TAURI_INTERNALS__?.invoke;
        if (typeof prev === 'function') {
          window.__TAURI_INTERNALS__.invoke = async (cmd, args = {}) => {
            if (cmd === 'plugin:dialog|open') {
              window.__TAURI_MOCK_CALLS__.push({ cmd, args });
              return 'D:\\\\synthetic\\\\selected_dir';
            }
            if (cmd === 'plugin:opener|open_path') {
              window.__TAURI_MOCK_CALLS__.push({ cmd, args });
              return null;
            }
            return await prev(cmd, args);
          };
        }
      })();`,
    });
    await session.page.goto(url, { waitUntil: 'networkidle' });
    await session.page.waitForTimeout(150);
    return await fn(session);
  } finally {
    await session?.close();
    await server.close();
  }
}

async function ensureDarkThemeIfLight(page) {
  const currentTheme = await page.evaluate(() => document.documentElement.dataset.theme || null);
  if (currentTheme === 'light') {
    const darkSwitchBtn = page
      .locator(
        'button:has-text("深色"), [role="radio"]:has-text("深色"), [role="tab"]:has-text("深色"), button[aria-label*="深色"], button[title*="深色"]',
      )
      .first();
    const genericToggleBtn = page
      .locator(
        'button[aria-label*="主题"], button[title*="主题"], button:has-text("切换主题"), button:has-text("外观"), button:has-text("主题")',
      )
      .first();
    if ((await darkSwitchBtn.count()) > 0) {
      await darkSwitchBtn.click();
    } else {
      assert(
        (await genericToggleBtn.count()) > 0,
        'data-theme="light" under dark colorScheme requires a dark/theme toggle button',
      );
      await genericToggleBtn.click();
    }
    await page.waitForTimeout(120);
  }
}

async function measureThreeColumnsAndTheme(page) {
  return await page.evaluate(() => {
    const parseRgba = (cssColor) => {
      const m = String(cssColor || '').match(
        /rgba?\(\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)(?:\s*[,/]\s*(\d*(?:\.\d+)?))?\s*\)/i,
      );
      if (!m) return null;
      const a = m[4] !== undefined ? Number(m[4]) : 1;
      if (!Number.isFinite(a) || a <= 0.05) return null;
      return { r: Number(m[1]), g: Number(m[2]), b: Number(m[3]), a };
    };
    const compositeOver = (fg, bg) => {
      const a = fg.a;
      return [
        fg.r * a + bg[0] * (1 - a),
        fg.g * a + bg[1] * (1 - a),
        fg.b * a + bg[2] * (1 - a),
      ];
    };
    const resolveEffectiveBg = (startEl) => {
      const layers = [];
      let cur = startEl;
      while (cur) {
        const parsed = parseRgba(getComputedStyle(cur).backgroundColor);
        if (parsed) {
          layers.push(parsed);
          if (parsed.a >= 0.99) break;
        }
        cur = cur.parentElement;
      }
      if (layers.length === 0) return null;
      const topOpaque = layers[layers.length - 1];
      if (topOpaque.a < 0.99) return null;
      let rgb = [topOpaque.r, topOpaque.g, topOpaque.b];
      for (let i = layers.length - 2; i >= 0; i -= 1) {
        rgb = compositeOver(layers[i], rgb);
      }
      return rgb;
    };
    const resolveEffectiveFg = (startEl) => {
      let cur = startEl;
      while (cur) {
        const parsed = parseRgba(getComputedStyle(cur).color);
        if (parsed) return [parsed.r, parsed.g, parsed.b];
        cur = cur.parentElement;
      }
      return null;
    };
    const relLuminance = ([r, g, b]) => {
      const lin = [r, g, b].map((c) => {
        const s = c / 255;
        return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
      });
      return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
    };
    const contrastRatio = (rgb1, rgb2) => {
      const l1 = relLuminance(rgb1);
      const l2 = relLuminance(rgb2);
      const lighter = Math.max(l1, l2);
      const darker = Math.min(l1, l2);
      return (lighter + 0.05) / (darker + 0.05);
    };

    const bodyText = document.body.innerText || '';
    const hasPlaceholder = bodyText.includes('基础框架已就绪');

    const findVisibleElementContaining = (needle) => {
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
      const matches = [];
      let node;
      while ((node = walker.nextNode())) {
        if (!(node instanceof HTMLElement)) continue;
        const rect = node.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) continue;
        const txt = node.innerText || '';
        if (txt.includes(needle)) {
          matches.push({ el: node, area: rect.width * rect.height });
        }
      }
      matches.sort((a, b) => a.area - b.area);
      return matches[0]?.el || null;
    };

    const clientAnchor = findVisibleElementContaining('桌面客户端 Alpha');
    const dialogAnchor =
      findVisibleElementContaining('项目讨论群 Alpha-Sentinel') ||
      document.querySelector('input[type="search"], input[placeholder*="搜索"], input[placeholder*="关键词"]');
    const visibleButtons = Array.from(document.querySelectorAll('button')).filter((b) => {
      const r = b.getBoundingClientRect();
      return r.width > 0 && r.height > 0;
    });
    const exportAnchor =
      visibleButtons.find((b) => {
        const t = (b.innerText || '').trim();
        return !/历史|目录|路径/.test(t) && /^(开始导出|立即导出|Export)/i.test(t);
      }) ||
      findVisibleElementContaining('图片与文档') ||
      findVisibleElementContaining('媒体策略') ||
      visibleButtons.find((b) => {
        const t = (b.innerText || '').trim();
        return !/历史|目录|路径/.test(t) && /^(导出选中|导出)/i.test(t);
      }) ||
      visibleButtons.find((b) => {
        const t = (b.innerText || '').trim();
        return !/历史|目录|路径/.test(t) && /(导出|Export)/i.test(t);
      });

    const ancestorsOf = (el) => {
      const list = [];
      let cur = el;
      while (cur && cur !== document.body) {
        list.push(cur);
        cur = cur.parentElement;
      }
      return list;
    };

    let panes = null;
    if (clientAnchor && dialogAnchor && exportAnchor) {
      const a1 = ancestorsOf(clientAnchor);
      const a2 = new Set(ancestorsOf(dialogAnchor));
      const a3 = new Set(ancestorsOf(exportAnchor));
      const common = a1.find((el) => a2.has(el) && a3.has(el));
      if (common) {
        const directPaneFor = (anchor) => {
          let cur = anchor;
          while (cur && cur.parentElement !== common) {
            cur = cur.parentElement;
          }
          return cur;
        };
        const p1 = directPaneFor(clientAnchor);
        const p2 = directPaneFor(dialogAnchor);
        const p3 = directPaneFor(exportAnchor);
        if (p1 && p2 && p3 && p1 !== p2 && p2 !== p3 && p1 !== p3) {
          panes = [p1, p2, p3].map((p) => {
            const r = p.getBoundingClientRect();
            const pBg = resolveEffectiveBg(p);
            const pFg = resolveEffectiveFg(p);
            return {
              tag: p.tagName,
              left: r.left,
              right: r.right,
              top: r.top,
              bottom: r.bottom,
              width: r.width,
              height: r.height,
              scrollWidth: p.scrollWidth,
              clientWidth: p.clientWidth,
              bgColor: pBg ? `rgb(${Math.round(pBg[0])}, ${Math.round(pBg[1])}, ${Math.round(pBg[2])})` : null,
              bgLuminance: pBg ? relLuminance(pBg) : null,
              contrast: pBg && pFg ? contrastRatio(pBg, pFg) : null,
            };
          });
        }
      }
    }

    const contentProbe =
      document.querySelector('main, #root > *, #root') || document.body;
    const bgRgb = resolveEffectiveBg(contentProbe);
    const fgRgb = resolveEffectiveFg(contentProbe);

    return {
      bodyText,
      hasPlaceholder,
      panes,
      innerWidth: window.innerWidth,
      innerHeight: window.innerHeight,
      docScrollWidth: document.documentElement.scrollWidth,
      docClientWidth: document.documentElement.clientWidth,
      dataTheme: document.documentElement.dataset.theme || null,
      bgColor: bgRgb ? `rgb(${Math.round(bgRgb[0])}, ${Math.round(bgRgb[1])}, ${Math.round(bgRgb[2])})` : null,
      fgColor: fgRgb ? `rgb(${Math.round(fgRgb[0])}, ${Math.round(fgRgb[1])}, ${Math.round(fgRgb[2])})` : null,
      bgLuminance: bgRgb ? relLuminance(bgRgb) : null,
      contrast: bgRgb && fgRgb ? contrastRatio(bgRgb, fgRgb) : null,
      mockCalls: (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd),
    };
  });
}

if (process.env.TG_ARCHIVE_E2E_LIST_ONLY !== '1') {
  test('T1-F13-01 [F13] Simplified Chinese neutral UI copy across M5 components and rendered DOM passes R5 audit', async () => {
    assertM5UiReady();

    const srcFiles = walkSourceFiles(path.join(WORKSPACE_ROOT, 'src'));
    assert(srcFiles.length >= 10, 'Expected full M5 src/ component tree');
    for (const file of srcFiles) {
      const content = fs.readFileSync(file, 'utf8');
      assertR5Neutral(content, path.relative(WORKSPACE_ROOT, file));
    }

    const dataset = generateSyntheticDialogs(40);
    await withBuiltViteApp({ mockState: { clients: dataset.clients, dialogs: dataset.dialogs } }, async (session) => {
      const text = await session.page.evaluate(() => document.body.innerText || '');
      assert(!text.includes('基础框架已就绪'), 'M1 placeholder text must not appear in M5 UI');
      assertR5Neutral(text, 'rendered DOM text');
      assert(/[\u4e00-\u9fff]{2,}/.test(text), 'Rendered UI must contain Simplified Chinese labels');
      assert(
        /(全部会话|活跃会话|会话|客户端)/.test(text) && /(导出|历史)/.test(text),
        'Rendered UI must display neutral Chinese archive & export labels',
      );
      assert.deepEqual(session.consoleErrors, [], `Unexpected console errors: ${session.consoleErrors.join('; ')}`);
      assert.deepEqual(session.pageErrors, [], `Unexpected page errors: ${session.pageErrors.join('; ')}`);
    });
  });

  test('T1-F13-02 [F13] Rendered macOS HIG three-column layout hydrates via scan_local_clients without M1 placeholder', async (t) => {
    assertM5UiReady();
    const dataset = generateSyntheticDialogs(50);

    await withBuiltViteApp(
      {
        viewport: { width: 1440, height: 900 },
        colorScheme: 'light',
        mockState: { clients: dataset.clients, dialogs: dataset.dialogs },
      },
      async (session) => {
        const metrics = await measureThreeColumnsAndTheme(session.page);
        assert(!metrics.hasPlaceholder, 'M1 placeholder "基础框架已就绪" must be replaced');
        assert(
          metrics.mockCalls.includes('scan_local_clients'),
          `Startup must invoke scan_local_clients, got calls: ${JSON.stringify(metrics.mockCalls)}`,
        );
        assert(
          Array.isArray(metrics.panes) && metrics.panes.length === 3,
          'UI must render 3 distinct layout columns (Sidebar, DialogListPane, ExportInspector)',
        );
        const [col1, col2, col3] = metrics.panes;
        assert(col1.width >= 180 && col1.height >= 400, `Column 1 too small: ${JSON.stringify(col1)}`);
        assert(col2.width >= 240 && col2.height >= 400, `Column 2 too small: ${JSON.stringify(col2)}`);
        assert(col3.width >= 220 && col3.height >= 400, `Column 3 too small: ${JSON.stringify(col3)}`);
        assert(
          col1.right <= col2.left + 2 && col2.right <= col3.left + 2,
          `Columns must be arranged left-to-right without overlap: ${JSON.stringify(metrics.panes)}`,
        );
        assert(
          metrics.docScrollWidth <= metrics.docClientWidth + 1,
          `Horizontal overflow detected: scrollWidth=${metrics.docScrollWidth}, clientWidth=${metrics.docClientWidth}`,
        );
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );

    await t.test('Folder filter retains selected folder across zero-match and reset transitions', async () => {
      const folderDataset = generateSyntheticDialogs(100);
      await withBuiltViteApp(
        {
          viewport: { width: 1280, height: 800 },
          colorScheme: 'light',
          mockState: { clients: folderDataset.clients, dialogs: folderDataset.dialogs },
        },
        async (session) => {
          const folderSelect = session.page.locator('select[aria-label="按文件夹筛选"]');
          const searchInput = session.page.locator('input[aria-label="搜索会话"]');

          assert.equal(await folderSelect.inputValue(), '');
          await session.page.getByText('共 100 个会话').waitFor({ state: 'visible', timeout: 3000 });
          const initialOptions = await folderSelect.locator('option').evaluateAll((opts) =>
            opts.map((o) => o.value),
          );
          for (const expectedOpt of ['', 'General', 'Updates', '常用群组', '技术频道', '项目归档']) {
            assert(
              initialOptions.includes(expectedOpt),
              `Initial folder options missing "${expectedOpt}": ${JSON.stringify(initialOptions)}`,
            );
          }

          await folderSelect.selectOption('常用群组');
          await session.page.getByText('共 35 个会话').waitFor({ state: 'visible', timeout: 3000 });
          assert.equal(await folderSelect.inputValue(), '常用群组');
          const afterFolderOptions = await folderSelect.locator('option').evaluateAll((opts) =>
            opts.map((o) => o.value),
          );
          assert(
            afterFolderOptions.includes('技术频道'),
            `Sibling folder "技术频道" must remain present: ${JSON.stringify(afterFolderOptions)}`,
          );

          await searchInput.fill('NONEXISTENT_QUERY_XYZ_999');
          await session.page.getByText('共 0 个会话').waitFor({ state: 'visible', timeout: 3000 });
          await session.page.getByText('暂无匹配的本地缓存会话').waitFor({ state: 'visible', timeout: 3000 });

          assert.equal(await folderSelect.inputValue(), '常用群组');
          const selectedLabel = await folderSelect.evaluate(
            (el) => el.options[el.selectedIndex]?.text ?? '',
          );
          assert.equal(selectedLabel, '常用群组');
          const zeroMatchOptions = await folderSelect.locator('option').evaluateAll((opts) =>
            opts.map((o) => o.value),
          );
          for (const expectedOpt of initialOptions) {
            assert(
              zeroMatchOptions.includes(expectedOpt),
              `Folder option "${expectedOpt}" must remain during zero-match query`,
            );
          }

          await searchInput.fill('');
          await session.page.getByText('共 35 个会话').waitFor({ state: 'visible', timeout: 3000 });
          assert.equal(await folderSelect.inputValue(), '常用群组');

          await folderSelect.selectOption('');
          await session.page.getByText('共 100 个会话').waitFor({ state: 'visible', timeout: 3000 });
          assert.equal(await folderSelect.inputValue(), '');

          assert.deepEqual(session.consoleErrors, []);
          assert.deepEqual(session.pageErrors, []);
        },
      );
    });
  });

  test('T1-F13-03 [F13] Light and dark theme tokens and live theme rendering meet WCAG contrast', async () => {
    assertM5UiReady();
    const css = readWorkspaceFile('src/index.css');
    for (const token of ['--bg-window', '--bg-sidebar', '--bg-content', '--text-primary', '--accent']) {
      assert(css.includes(token), `src/index.css must define ${token}`);
    }
    assert.match(css, /:root\[data-theme="dark"\]/);
    assert.match(css, /prefers-color-scheme:\s*dark/);

    const dataset = generateSyntheticDialogs(30);
    const lightMetrics = await withBuiltViteApp(
      { viewport: { width: 1440, height: 900 }, colorScheme: 'light', mockState: { clients: dataset.clients, dialogs: dataset.dialogs } },
      async (session) => {
        const m = await measureThreeColumnsAndTheme(session.page);
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
        return m;
      },
    );
    const darkMetrics = await withBuiltViteApp(
      { viewport: { width: 1440, height: 900 }, colorScheme: 'dark', mockState: { clients: dataset.clients, dialogs: dataset.dialogs } },
      async (session) => {
        await ensureDarkThemeIfLight(session.page);
        const m = await measureThreeColumnsAndTheme(session.page);
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
        return m;
      },
    );

    assert(lightMetrics.bgLuminance !== null && lightMetrics.bgLuminance > 0.65, `Light background luminance expected > 0.65, got ${lightMetrics.bgLuminance}`);
    assert(darkMetrics.bgLuminance !== null && darkMetrics.bgLuminance < 0.25, `Dark background luminance expected < 0.25, got ${darkMetrics.bgLuminance}`);
    assert(lightMetrics.contrast >= 4.5, `Light theme contrast expected >= 4.5, got ${lightMetrics.contrast}`);
    assert(darkMetrics.contrast >= 4.5, `Dark theme contrast expected >= 4.5, got ${darkMetrics.contrast}`);
    assert(Array.isArray(lightMetrics.panes) && lightMetrics.panes.length === 3, 'Light mode must render 3 panes');
    assert(Array.isArray(darkMetrics.panes) && darkMetrics.panes.length === 3, 'Dark mode must render 3 panes');
    for (let i = 0; i < 3; i += 1) {
      const lp = lightMetrics.panes[i];
      const dp = darkMetrics.panes[i];
      assert(lp.bgLuminance !== null && lp.bgLuminance > 0.65, `Light pane[${i}] luminance expected > 0.65, got ${lp.bgLuminance}`);
      assert(dp.bgLuminance !== null && dp.bgLuminance < 0.25, `Dark pane[${i}] luminance expected < 0.25, got ${dp.bgLuminance}`);
      assert.notEqual(dp.bgColor, lp.bgColor, `Pane[${i}] background must change between light and dark`);
      assert(lp.contrast >= 4.5, `Light pane[${i}] contrast expected >= 4.5, got ${lp.contrast}`);
      assert(dp.contrast >= 4.5, `Dark pane[${i}] contrast expected >= 4.5, got ${dp.contrast}`);
    }
  });

  test('T1-F13-04 [F13] IPC contract alignment across src/types/ipc.ts, src/lib/tauri.ts, models.rs, error.rs, and commands.rs', () => {
    const ipcTs = readWorkspaceFile('src/types/ipc.ts');
    const modelsRs = readWorkspaceFile('src-tauri/src/models.rs');
    const errorRs = readWorkspaceFile('src-tauri/src/error.rs');
    const commandsRs = readWorkspaceFile('src-tauri/src/commands.rs');
    const tauriTs = readWorkspaceFile('src/lib/tauri.ts');
    const libRs = readWorkspaceFile('src-tauri/src/lib.rs');

    for (const typeName of [
      'ProxyMode',
      'ProxyConfig',
      'ChatType',
      'MediaPolicy',
      'AccountSlot',
      'ClientWithAccounts',
      'DialogItem',
      'DialogQueryFilter',
      'SyncDialogsRequest',
      'ExportTarget',
      'ExportTaskRequest',
      'ExportRunSummary',
      'SyncProgressEvent',
      'ExportProgressEvent',
    ]) {
      assert(ipcTs.includes(typeName), `src/types/ipc.ts missing ${typeName}`);
      assert(modelsRs.includes(typeName), `src-tauri/src/models.rs missing ${typeName}`);
    }

    for (const enumVal of [
      'system',
      'direct',
      'custom',
      'private_group',
      'supergroup',
      'basic_group',
      'channel',
      'direct_message',
      'all',
      'documents_and_images',
      'images_only',
      'documents_only',
      'metadata_only',
    ]) {
      assert(ipcTs.includes(`"${enumVal}"`), `ipc.ts missing enum literal "${enumVal}"`);
    }

    for (const code of [
      'io_error',
      'database_error',
      'serialization_error',
      'invalid_input',
      'not_found',
      'passcode_required',
      'invalid_passcode',
      'key_file_not_found',
      'no_accounts',
      'client_running_confirmation_required',
      'process_guard_error',
      'proxy_config_error',
      'telegram_error',
      'cancelled',
      'internal_error',
    ]) {
      assert(ipcTs.includes(`"${code}"`), `ipc.ts missing UiErrorCode "${code}"`);
      assert(errorRs.includes(`"${code}"`), `error.rs missing UiError code "${code}"`);
    }

    for (const cmd of [
      'scan_local_clients',
      'add_scan_root',
      'update_client_settings',
      'unlock_client_passcode',
      'lock_client_passcode',
      'sync_active_dialogs',
      'query_cached_dialogs',
      'start_export_task',
      'cancel_active_task',
      'get_export_history',
      'open_path_in_explorer',
    ]) {
      assert(commandsRs.includes(`fn ${cmd}`), `src-tauri/src/commands.rs missing #[tauri::command] ${cmd}`);
      assert(libRs.includes(cmd), `src-tauri/src/lib.rs must register ${cmd} in generate_handler!`);
      assert(tauriTs.includes(cmd), `src/lib/tauri.ts missing invoke wrapper for ${cmd}`);
    }
  });

  test('T1-F13-05 [F13] Simplified Chinese neutral README.md and pnpm build dist/ emission', () => {
    const readme = readWorkspaceFile('README.md');
    assertR5Neutral(readme, 'README.md');
    for (const phrase of ['核心特性', '只读与隐私安全设计', '本地开发与构建', 'GetDialogs', 'GetDialogFilters', 'GetHistory', 'upload.getFile', 'cargo test', 'pnpm build', 'pnpm tauri build --debug --no-bundle']) {
      assert(readme.includes(phrase), `README.md missing expected section/command: ${phrase}`);
    }

    const build = runWorkspaceCommand('pnpm', ['build'], { cwd: WORKSPACE_ROOT });
    assert.equal(build.status, 0, `pnpm build failed:\n${build.stdout}\n${build.stderr}`);
    const distHtml = path.join(WORKSPACE_ROOT, 'dist', 'index.html');
    assert(fs.existsSync(distHtml), 'dist/index.html must exist after pnpm build');
    const html = fs.readFileSync(distHtml, 'utf8');
    assert(html.includes('lang="zh-CN"'), 'dist/index.html should declare lang="zh-CN"');
  });
}
