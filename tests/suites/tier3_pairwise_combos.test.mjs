import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';
import { launchBrowserSession } from '../helpers/browser.mjs';
import {
  TESTS_DIR,
  WORKSPACE_ROOT,
  assertR5Neutral,
  createSyntheticAppDb,
  generateSyntheticDialogs,
  querySyntheticAppDb,
  withTempDir,
} from '../helpers/fixtures.mjs';
import {
  isPidAlive,
  runBundleProbe,
  runCargoTestFilter,
  runRustHarnessTest,
  runWorkspaceCommand,
  spawnDummyProcess,
} from '../helpers/proc_proxy.mjs';
import {
  validateChatMarkdown,
  validateExportRunSummary,
  validateManifestJson,
  validateMessagesJsonl,
  validateSummaryJson,
  validateWindowsSafePath,
} from '../helpers/schema_validator.mjs';
import { injectTauriMock } from '../helpers/tauri_mock.mjs';

export const SUITE_CASES = Object.freeze([
  { id: 'T3-01', tier: 3, feature: 'F2,F4,F5', description: 'Multi-client & multi-account discovery + canonical dedup + per-client mutex isolation' },
  { id: 'T3-02', tier: 3, feature: 'F2,F3,F7', description: 'Passcode-locked tdata + in-memory unlock + live sync + lock_client_passcode zeroization' },
  { id: 'T3-03', tier: 3, feature: 'F4,F5,F6', description: 'Renamed .exe -workdir process + WM_CLOSE guard + HTTP CONNECT proxy + RAII relaunch' },
  { id: 'T3-04', tier: 3, feature: 'F6,F7', description: 'ProxyServer multi-protocol + loopback SOCKS5 relay + GetDialogFilters + iter_dialogs' },
  { id: 'T3-05', tier: 3, feature: 'F7,F8', description: 'Date presets (本月/上月/近 7 天) + three-stage pruning + SQLite cache persistence' },
  { id: 'T3-06', tier: 3, feature: 'F7,F8', description: '5,000-dialog SQLite cache + folder + CJK keyword + multi-chat-type in < 100 ms' },
  { id: 'T3-07', tier: 3, feature: 'F9,F10', description: 'Multi-account export + InitTakeoutSession + documents_and_images preset + size limit' },
  { id: 'T3-08', tier: 3, feature: 'F9,F12', description: 'Takeout fallback to GetHistory + reply snippet + speaker mapping + chat.md + messages.jsonl' },
  { id: 'T3-09', tier: 3, feature: 'F8,F9,F10', description: 'Initial full export + new messages + incremental watermark resume + skip existing media' },
  { id: 'T3-10', tier: 3, feature: 'F12', description: 'Windows reserved name (CON) + long Unicode title + MAX_PATH media + manifest.json integrity' },
  { id: 'T3-11', tier: 3, feature: 'F5,F8,F11', description: 'Active batch export + mid-task cancel_active_task() + < 3s RAII relaunch + partial history run' },
  { id: 'T3-12', tier: 3, feature: 'F6,F10,F12', description: 'ProxyEnable=0 Direct/TUN + metadata_only export + negative timezone offset formatting' },
  { id: 'T3-13', tier: 3, feature: 'F6,F8,F13', description: 'Client settings update (display_name, socks5://, auto_restart=false) + SQLite persistence + UI reload' },
  { id: 'T3-14', tier: 3, feature: 'F8,F13', description: 'Rendered UI (light, 1024x680) + 5,000 virtualized dialogs + filter + ExportInspector trigger' },
  { id: 'T3-15', tier: 3, feature: 'F3,F11,F13', description: 'Rendered UI (dark, 1440x900) + PasscodeModal + live Channel progress + HistoryView switch' },
  { id: 'T3-16', tier: 3, feature: 'F12,F14', description: 'Full bundle schema (summary/manifest/chat.md/messages.jsonl/media) + R5 repo hygiene' },
]);

const RUST_HARNESS_DIR = path.join(TESTS_DIR, 'rust_harness');

function srcTauriDir() {
  const dir = path.join(WORKSPACE_ROOT, 'src-tauri');
  if (!fs.existsSync(path.join(dir, 'Cargo.toml'))) {
    throw new Error(`Missing src-tauri/Cargo.toml at ${dir}`);
  }
  return dir;
}

function readProductFile(relPath) {
  const full = path.join(WORKSPACE_ROOT, relPath);
  if (!fs.existsSync(full)) {
    throw new Error(`Missing product file: ${relPath} (expected at ${full})`);
  }
  return fs.readFileSync(full, 'utf8');
}

function assertM5UiReady() {
  for (const rel of [
    'src/App.tsx',
    'src/lib/tauri.ts',
    'src/stores/appStore.ts',
    'src/components/Sidebar.tsx',
    'src/components/DialogListPane.tsx',
    'src/components/ExportInspector.tsx',
    'src/components/HistoryView.tsx',
    'src/components/ClientSettingsModal.tsx',
    'src/components/PasscodeModal.tsx',
  ]) {
    readProductFile(rel);
  }
  assert(!readProductFile('src/App.tsx').includes('基础框架已就绪'), 'M1 placeholder must be replaced');
}

async function withBuiltViteApp({ viewport = { width: 1440, height: 900 }, colorScheme = 'light', mockState = {} }, fn) {
  const build = runWorkspaceCommand('pnpm', ['build'], { cwd: WORKSPACE_ROOT });
  assert.equal(build.status, 0, `pnpm build failed:\n${build.stdout}\n${build.stderr}`);
  const viteEntry = path.join(WORKSPACE_ROOT, 'node_modules', 'vite', 'dist', 'node', 'index.js');
  const { preview } = await import(pathToFileURL(viteEntry).href);
  const server = await preview({
    root: WORKSPACE_ROOT,
    preview: { host: '127.0.0.1', port: 0, strictPort: false, open: false },
    logLevel: 'silent',
  });

  let session = null;
  try {
    const addr = server.httpServer.address();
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

async function locateExportBtn(page) {
  const idx = await page.evaluate(() => {
    const exclude = /历史|目录|路径|设置|配置/;
    const patterns = [
      /^(开始导出|立即导出|Export)/i,
      /^(开始导出|立即导出|导出选中|Export)/i,
      /导出/,
    ];
    const buttons = Array.from(document.querySelectorAll('button'));
    const isVisible = (el) => {
      const r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden';
    };
    for (const pat of patterns) {
      const foundIdx = buttons.findIndex((b) => {
        if (!isVisible(b)) return false;
        const t = (b.innerText || '').trim();
        return !exclude.test(t) && pat.test(t);
      });
      if (foundIdx >= 0) return foundIdx;
    }
    return -1;
  });
  if (idx >= 0) {
    return page.locator('button').nth(idx);
  }
  return page
    .locator('button')
    .filter({ hasText: /导出/, hasNotText: /历史|目录|路径|设置|配置/ })
    .first();
}

async function locateCancelBtn(page, timeoutMs = 2500) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const idx = await page.evaluate(() => {
      const buttons = Array.from(document.querySelectorAll('button'));
      return buttons.findIndex((b) => {
        const r = b.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0 || getComputedStyle(b).visibility === 'hidden') {
          return false;
        }
        const t = (b.innerText || '').trim();
        return !/全选|选择/.test(t) && /^(取消导出|取消任务|停止导出|中止导出|取消)$/i.test(t);
      });
    });
    if (idx >= 0) {
      return page.locator('button').nth(idx);
    }
    await page.waitForTimeout(25);
  }
  return page
    .locator('button')
    .filter({
      hasText: /^\s*(取消导出|取消任务|停止导出|中止导出|取消)\s*$/i,
      hasNotText: /全选|选择/,
    })
    .first();
}

async function checkDialogRowCheckbox(page, titleText = '项目讨论群 Alpha-Sentinel') {
  const rowCheckboxIdx = await page.evaluate((needle) => {
    const allCbs = Array.from(document.querySelectorAll('input[type="checkbox"]'));
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
    const leafMatches = [];
    let node;
    while ((node = walker.nextNode())) {
      if (!(node instanceof HTMLElement)) continue;
      const rect = node.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0 || getComputedStyle(node).visibility === 'hidden') continue;
      const txt = node.innerText || '';
      if (!txt.includes(needle)) continue;
      const hasChildMatch = Array.from(node.children).some(
        (child) => child instanceof HTMLElement && (child.innerText || '').includes(needle),
      );
      if (!hasChildMatch) {
        leafMatches.push(node);
      }
    }

    const isInvalidContainer = (el) => {
      if (!el || el === document.body || el === document.documentElement) return true;
      if (el.closest('aside')) return true;
      if (
        el.querySelector(
          'select, input[type="search"], input[placeholder*="搜索"], input[placeholder*="关键词"], input[placeholder*="筛选"]',
        )
      ) {
        return true;
      }
      if (el.querySelectorAll('[data-index]').length > 1) return true;
      if (
        !el.matches('[data-index], tr, [role="row"]') &&
        Array.from(el.querySelectorAll('li')).filter((li) => li.querySelector('input[type="checkbox"]')).length > 1
      ) {
        return true;
      }
      if (el.querySelectorAll('tr').length > 1) return true;
      if (el.querySelectorAll('[role="row"]').length > 1) return true;
      const txt = el.innerText || '';
      if (/开始导出|立即导出|导出目录|输出目录|增量|Markdown|JSONL|媒体策略|输出格式/.test(txt)) {
        return true;
      }
      return false;
    };

    for (const el of leafMatches) {
      const rowHint = el.closest('[data-index], li, tr, [role="row"]');
      if (rowHint && !isInvalidContainer(rowHint)) {
        const cbs = Array.from(rowHint.querySelectorAll('input[type="checkbox"]'));
        if (cbs.length === 1) {
          const idx = allCbs.indexOf(cbs[0]);
          if (idx >= 0) return idx;
        }
      }
    }

    for (const el of leafMatches) {
      let cur = el;
      while (cur && cur !== document.body && cur !== document.documentElement) {
        if (isInvalidContainer(cur)) break;
        const cbs = Array.from(cur.querySelectorAll('input[type="checkbox"]'));
        if (cbs.length === 1) {
          const idx = allCbs.indexOf(cbs[0]);
          if (idx >= 0) return idx;
        }
        if (cbs.length > 1) break;
        cur = cur.parentElement;
      }
    }

    return -1;
  }, titleText);

  if (rowCheckboxIdx >= 0) {
    const cb = page.locator('input[type="checkbox"]').nth(rowCheckboxIdx);
    if ((await cb.count()) > 0 && !(await cb.isChecked())) {
      await cb.check();
    }
    return;
  }

  const dataIndexCb = page.locator('[data-index] input[type="checkbox"]').first();
  if ((await dataIndexCb.count()) > 0) {
    if (!(await dataIndexCb.isChecked())) {
      await dataIndexCb.check();
    }
    return;
  }

  const firstCheckbox = page.locator('input[type="checkbox"]').first();
  if ((await firstCheckbox.count()) > 0 && !(await firstCheckbox.isChecked())) {
    await firstCheckbox.check();
  }
}

async function ensureAndVerifyDarkTheme(page) {
  const initialTheme = await page.evaluate(() => document.documentElement.dataset.theme || null);
  if (initialTheme !== 'dark') {
    const darkSwitchBtn = page
      .locator(
        'button:has-text("深色"), [role="radio"]:has-text("深色"), [role="tab"]:has-text("深色"), button[aria-label*="深色"], button[title*="深色"]',
      )
      .first();
    const genericThemeBtn = page
      .locator(
        'button[aria-label*="主题"], button[title*="主题"], button:has-text("切换主题"), button:has-text("外观"), button:has-text("主题")',
      )
      .first();
    if ((await darkSwitchBtn.count()) > 0) {
      await darkSwitchBtn.click();
      await page.waitForTimeout(120);
    } else if (initialTheme === 'light' && (await genericThemeBtn.count()) > 0) {
      await genericThemeBtn.click();
      await page.waitForTimeout(120);
    }
  }

  const darkCheck = await page.evaluate(() => {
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
    const relLum = ([r, g, b]) => {
      const lin = [r, g, b].map((c) => {
        const s = c / 255;
        return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
      });
      return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
    };
    const contentProbe = document.querySelector('main, #root > *, #root') || document.body;
    const bgRgb = resolveEffectiveBg(contentProbe);
    return {
      dataTheme: document.documentElement.dataset.theme || null,
      bgLuminance: bgRgb ? relLum(bgRgb) : null,
    };
  });

  assert.notEqual(
    darkCheck.dataTheme,
    'light',
    `T3-15 dark mode failed: data-theme remained "light" (bgLuminance=${darkCheck.bgLuminance})`,
  );
  assert(
    darkCheck.bgLuminance !== null && darkCheck.bgLuminance < 0.25,
    `T3-15 dark mode must apply dark background (bgLuminance < 0.25), got dataTheme=${darkCheck.dataTheme}, bgLuminance=${darkCheck.bgLuminance}`,
  );
}

if (process.env.TG_ARCHIVE_E2E_LIST_ONLY !== '1') {
  test('T3-01 [F2,F4,F5] Multi-client & multi-account discovery + canonical dedup + per-client mutex isolation', async () => {
    readProductFile('src-tauri/src/discovery/scanner.rs');
    readProductFile('src-tauri/src/discovery/process_guard.rs');
    readProductFile('src-tauri/src/telegram/tdata_bridge.rs');
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_01_multi_client_discovery_dedup_store_and_mutex', {
      testTarget: 'e2e_scenario_probes',
    });
    runRustHarnessTest(TESTS_DIR, 'e2e_f2_models_ipc_serialization_contract');
    runRustHarnessTest(TESTS_DIR, 'e2e_f3_schema_has_zero_secret_columns_on_disk');
    runCargoTestFilter(RUST_HARNESS_DIR, 't4_s6_store_rejects_missing_client_and_keeps_zero_secrets', {
      testTarget: 'e2e_scenario_probes',
    });

    let targetProc = null;
    let unrelatedProc = null;
    try {
      targetProc = await spawnDummyProcess({ args: ['-workdir', 'D:\\synthetic\\portable_alpha'] });
      unrelatedProc = await spawnDummyProcess({ args: ['-workdir', 'D:\\synthetic\\portable_beta'] });
      assert(isPidAlive(targetProc.pid) && isPidAlive(unrelatedProc.pid));
      const exitRes = await targetProc.requestGracefulExit(2000);
      assert.equal(exitRes.exited, true);
      assert.equal(isPidAlive(unrelatedProc.pid), true, 'Unrelated client process must remain untouched');
    } finally {
      await targetProc?.forceKill();
      await unrelatedProc?.forceKill();
    }
  });

  test('T3-02 [F2,F3,F7] Passcode-locked tdata + in-memory unlock + live sync + lock_client_passcode zeroization', async () => {
    const bridge = readProductFile('src-tauri/src/telegram/tdata_bridge.rs');
    const commands = readProductFile('src-tauri/src/commands.rs');
    readProductFile('src-tauri/src/telegram/active_filter.rs');
    assert.match(bridge, /zeroize/i);
    assert(commands.includes('unlock_client_passcode') && commands.includes('lock_client_passcode'));
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_02_passcode_unlock_sync_guard_and_zeroization', {
      testTarget: 'e2e_scenario_probes',
    });
    assertM5UiReady();

    const dataset = generateSyntheticDialogs(30);
    dataset.clients[1].passcode_locked = true;
    dataset.clients[1].passcode_unlocked = false;

    await withBuiltViteApp(
      { mockState: { clients: dataset.clients, dialogs: dataset.dialogs, passcodes: { client_beta: 'secret-pass' } } },
      async (session) => {
        const betaCard = session.page.locator('aside div.rounded-xl').filter({ hasText: '桌面客户端 Beta' }).first();
        await betaCard.waitFor({ state: 'visible', timeout: 3000 });

        // 1. Clicking Sync on locked client opens PasscodeModal automatically via passcode_required
        await betaCard.locator('button:has-text("同步")').first().click();
        const modal = session.page.locator('[role="dialog"][aria-label="解锁本地密码"]');
        await modal.waitFor({ state: 'visible', timeout: 3000 });

        // 2. Wrong passcode shows invalid_passcode alert without closing modal
        const pwdInput = modal.locator('input[type="password"]');
        await pwdInput.fill('bad');
        await modal.locator('button[type="submit"]').click();
        await modal.locator('[role="alert"]').waitFor({ state: 'visible', timeout: 3000 });

        // 3. Valid passcode unlocks, closes modal, and retries pending sync
        await pwdInput.fill('secret-pass');
        await modal.locator('button[type="submit"]').click();
        await modal.waitFor({ state: 'hidden', timeout: 3000 });
        await betaCard.locator('button[aria-label="锁定"]').waitFor({ state: 'visible', timeout: 3000 });
        await session.page.waitForFunction(() => {
          const calls = (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd);
          const unlockIdx = calls.lastIndexOf('unlock_client_passcode');
          return unlockIdx !== -1 && calls.slice(unlockIdx + 1).includes('sync_active_dialogs');
        }, { timeout: 3000 });

        // 4. Explicit lock button calls lock_client_passcode and restores locked state
        await betaCard.locator('button[aria-label="锁定"]').click();
        await betaCard.locator('button[aria-label="解锁"]').waitFor({ state: 'visible', timeout: 3000 });

        // 5. Subsequent sync after lock fails with passcode_required and reopens PasscodeModal
        await betaCard.locator('button:has-text("同步")').first().click();
        await modal.waitFor({ state: 'visible', timeout: 3000 });

        const calls = await session.page.evaluate(() =>
          (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd),
        );
        const unlockIdx = calls.lastIndexOf('unlock_client_passcode');
        const lockIdx = calls.indexOf('lock_client_passcode');
        const syncIndices = calls.reduce((acc, cmd, idx) => {
          if (cmd === 'sync_active_dialogs') acc.push(idx);
          return acc;
        }, []);

        assert(unlockIdx !== -1, 'Expected unlock_client_passcode call');
        assert(lockIdx !== -1, 'Expected lock_client_passcode call');
        assert(
          syncIndices.length >= 3,
          `Expected >= 3 sync_active_dialogs calls (pre-unlock, post-unlock retry, post-lock), got ${syncIndices.length}: ${JSON.stringify(calls)}`,
        );
        assert(
          syncIndices.some((idx) => idx > unlockIdx && idx < lockIdx),
          `Expected post-unlock sync_active_dialogs between unlock (${unlockIdx}) and lock (${lockIdx}): ${JSON.stringify(calls)}`,
        );
        assert(
          syncIndices[syncIndices.length - 1] > lockIdx,
          `Expected post-lock sync_active_dialogs after lock (${lockIdx}): ${JSON.stringify(calls)}`,
        );
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T3-03 [F4,F5,F6] Renamed .exe -workdir process + WM_CLOSE guard + HTTP CONNECT proxy + RAII relaunch', () => {
    const scanner = readProductFile('src-tauri/src/discovery/scanner.rs');
    const guard = readProductFile('src-tauri/src/discovery/process_guard.rs');
    readProductFile('src-tauri/src/telegram/proxy.rs');
    assert(scanner.includes('-workdir'));
    assert(guard.includes('WM_CLOSE'));
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_03_workdir_process_guard_http_connect_and_raii_relaunch', {
      testTarget: 'e2e_scenario_probes',
    });
  });

  test('T3-04 [F6,F7] ProxyServer multi-protocol + loopback SOCKS5 relay + GetDialogFilters + iter_dialogs', () => {
    const proxyRs = readProductFile('src-tauri/src/telegram/proxy.rs');
    const filterRs = readProductFile('src-tauri/src/telegram/active_filter.rs');
    assert(filterRs.includes('GetDialogFilters'));
    assert(filterRs.includes('iter_dialogs'));
    assert(proxyRs.includes('ProxyServer') || proxyRs.includes('socks5'));
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_04_proxy_multiprotocol_relay_and_dialog_filters', {
      testTarget: 'e2e_scenario_probes',
    });
  });

  test('T3-05 [F7,F8] Date presets (本月/上月/近 7 天) + three-stage pruning + SQLite cache persistence', async () => {
    const activeFilter = readProductFile('src-tauri/src/telegram/active_filter.rs');
    assert(activeFilter.includes('GetHistory'));
    assertM5UiReady();

    runCargoTestFilter(RUST_HARNESS_DIR, 't3_05_date_range_bounds_and_cache_persistence', {
      testTarget: 'e2e_scenario_probes',
    });

    const now = new Date();
    const nowSec = Math.floor(now.getTime() / 1000);
    const startOfThisMonthSec = Math.floor(
      new Date(now.getFullYear(), now.getMonth(), 1, 0, 0, 0, 0).getTime() / 1000,
    );
    const recentTs = Math.min(nowSec - 1, Math.max(startOfThisMonthSec + 1, nowSec - 3600));
    const lastMonthMidTs = Math.floor(
      new Date(now.getFullYear(), now.getMonth() - 1, 15, 12, 0, 0, 0).getTime() / 1000,
    );
    const oldTs = nowSec - 730 * 86400;

    const base = generateSyntheticDialogs(3);
    base.dialogs[0].title = '本月近期会话';
    base.dialogs[0].last_message_at = recentTs;
    base.dialogs[1].title = '上月归档会话';
    base.dialogs[1].last_message_at = lastMonthMidTs;
    base.dialogs[2].title = '往年历史会话';
    base.dialogs[2].last_message_at = oldTs;

    await withBuiltViteApp({ mockState: { clients: base.clients, dialogs: base.dialogs } }, async (session) => {
      await session.page.locator('button:has-text("近 7 天")').click();
      await session.page.waitForFunction(() => {
        const txt = document.body.innerText || '';
        return txt.includes('本月近期会话') && !txt.includes('上月归档会话') && !txt.includes('往年历史会话');
      }, null, { timeout: 2500 });

      await session.page.locator('button:has-text("本月")').click();
      await session.page.waitForFunction(() => {
        const txt = document.body.innerText || '';
        return txt.includes('本月近期会话') && !txt.includes('上月归档会话') && !txt.includes('往年历史会话');
      }, null, { timeout: 2500 });

      await session.page.locator('button:has-text("上月")').click();
      await session.page.waitForFunction(() => {
        const txt = document.body.innerText || '';
        return txt.includes('上月归档会话') && !txt.includes('本月近期会话') && !txt.includes('往年历史会话');
      }, null, { timeout: 2500 });

      await session.page.locator('button:has-text("全部时间")').click();
      await session.page.waitForFunction(() => {
        const txt = document.body.innerText || '';
        return txt.includes('本月近期会话') && txt.includes('上月归档会话') && txt.includes('往年历史会话');
      }, null, { timeout: 2500 });

      const queryCalls = await session.page.evaluate(() =>
        (window.__TAURI_MOCK_CALLS__ || [])
          .filter((c) => c.cmd === 'query_cached_dialogs')
          .map((c) => c.args?.filter || c.args),
      );
      assert(
        queryCalls.some((f) => typeof f.start_ts === 'number' && typeof f.end_ts === 'number'),
        'Date preset clicks must dispatch bounded start_ts/end_ts to query_cached_dialogs',
      );
      assert.deepEqual(session.consoleErrors, []);
      assert.deepEqual(session.pageErrors, []);
    });
  });

  test('T3-06 [F7,F8] 5,000-dialog SQLite cache + folder + CJK keyword + multi-chat-type in < 100 ms', async () => {
    readProductFile('src-tauri/src/telegram/active_filter.rs');
    readProductFile('src-tauri/src/commands.rs');

    runCargoTestFilter(RUST_HARNESS_DIR, 'scenario_s2_5k_multi_criteria_under_100ms', {
      testTarget: 'e2e_scenario_probes',
    });

    await withTempDir('t3-06', async (dir) => {
      const dbPath = path.join(dir, 'app.db');
      const dataset = generateSyntheticDialogs(5000);
      const db = createSyntheticAppDb(dbPath, dataset);
      try {
        const started = performance.now();
        const rows = querySyntheticAppDb(db, {
          account_ids: ['acc_1001', 'acc_1002'],
          start_ts: dataset.baseTs - 30 * 86400,
          end_ts: dataset.baseTs,
          chat_types: ['private_group', 'supergroup'],
          folder: '项目归档',
          keyword: 'Alpha-Sentinel',
        });
        const elapsedMs = performance.now() - started;
        assert.equal(rows.length, 1);
        assert.equal(rows[0].title, '项目讨论群 Alpha-Sentinel');
        assert(elapsedMs < 100, `node:sqlite 5k multi-criteria query took ${elapsedMs.toFixed(1)} ms`);
      } finally {
        db.close();
      }
    });
  });

  test('T3-07 [F9,F10] Multi-account export + InitTakeoutSession + documents_and_images preset + size limit', () => {
    const exporter = readProductFile('src-tauri/src/telegram/exporter.rs');
    assert(exporter.includes('InitTakeoutSession'));
    runCargoTestFilter(srcTauriDir(), 'takeout_fallback_pagination_watermark_speakers_and_reply_snippets');
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_07_multi_account_takeout_documents_and_images_limit', {
      testTarget: 'e2e_scenario_probes',
    });
  });

  test('T3-08 [F9,F12] Takeout fallback to GetHistory + reply snippet + speaker mapping + chat.md + messages.jsonl', async () => {
    const exporter = readProductFile('src-tauri/src/telegram/exporter.rs');
    readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    assert(exporter.includes('GetHistory'));
    runCargoTestFilter(srcTauriDir(), 'exporter');
    runCargoTestFilter(srcTauriDir(), 'agent_bundle');

    await withTempDir('t3-08-bundle', async (dir) => {
      const meta = runBundleProbe(dir);
      const d = meta.dialogs[0];
      assert(d, 'bundle_probe must emit dialog 0');
      const chatMd = fs.readFileSync(d.markdown_path, 'utf8');
      const jsonl = fs.readFileSync(d.jsonl_path, 'utf8');
      assert.equal(validateChatMarkdown(chatMd), true);
      assert.equal(validateMessagesJsonl(jsonl), true);
      assert(chatMd.includes('Alice') && chatMd.includes('Bob'), 'chat.md must contain mapped speakers');
      assert(chatMd.includes('↩ #101'), 'chat.md must contain reply snippet reference');
      const records = jsonl
        .trim()
        .split(/\r?\n/)
        .map((line) => JSON.parse(line));
      assert(records.some((r) => r.reply_to_msg_id === 101 && typeof r.reply_snippet === 'string'));
    });
  });

  test('T3-09 [F8,F9,F10] Initial full export + new messages + incremental watermark resume + skip existing media', () => {
    readProductFile('src-tauri/src/telegram/exporter.rs');
    runCargoTestFilter(srcTauriDir(), 'exporter');
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_09_watermark_monotonicity_and_run_history', {
      testTarget: 'e2e_scenario_probes',
    });
  });

  test('T3-10 [F12] Windows reserved name (CON) + long Unicode title + MAX_PATH media + manifest.json integrity', async () => {
    readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    runCargoTestFilter(srcTauriDir(), 'agent_bundle');

    assert.equal(validateWindowsSafePath('acc_1001/CON/manifest.json').valid, false);
    assert.equal(validateWindowsSafePath('acc_1001/CON .txt').valid, false);
    const maxValid = 'a'.repeat(259);
    const overMax = 'a'.repeat(260);
    assert.equal(validateWindowsSafePath(maxValid).valid, true);
    assert.equal(validateWindowsSafePath(overMax).valid, false);

    await withTempDir('t3-10-bundle', async (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      for (const d of meta.dialogs) {
        const manifest = JSON.parse(fs.readFileSync(d.manifest_path, 'utf8'));
        assert.equal(validateManifestJson(manifest), true);
        assert.equal(
          validateWindowsSafePath(`${d.rel_path}/manifest.json`, meta.bundle_root).valid,
          true,
        );
        for (const m of d.media_files) {
          assert.equal(
            validateWindowsSafePath(`${d.rel_path}/${m}`, meta.bundle_root).valid,
            true,
          );
        }
      }
    });
  });

  test('T3-11 [F5,F8,F11] Active batch export + mid-task cancel_active_task() + < 3s RAII relaunch + partial history run', async () => {
    readProductFile('src-tauri/src/telegram/exporter.rs');
    readProductFile('src-tauri/src/discovery/process_guard.rs');
    const commands = readProductFile('src-tauri/src/commands.rs');
    assert(commands.includes('cancel_active_task'));
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_11_real_export_batch_cancel_raii_relaunch_under_3s_and_history', {
      testTarget: 'e2e_scenario_probes',
    });
    assertM5UiReady();

    const dataset = generateSyntheticDialogs(25);
    await withBuiltViteApp({ mockState: { clients: dataset.clients, dialogs: dataset.dialogs } }, async (session) => {
      const selectAllBtn = session.page
        .locator('button:has-text("全选"), button:has-text("全部选择")')
        .first();
      if ((await selectAllBtn.count()) > 0) {
        await selectAllBtn.click();
      } else {
        const selectAllCheckbox = session.page
          .locator('input[aria-label*="全选"], label:has-text("全选") input[type="checkbox"]')
          .first();
        if ((await selectAllCheckbox.count()) > 0) {
          await selectAllCheckbox.check();
        } else {
          const dialogCheckboxes = session.page.locator('input[type="checkbox"]');
          const cbCount = await dialogCheckboxes.count();
          const targetCount = Math.min(12, cbCount);
          for (let i = 0; i < targetCount; i += 1) {
            const cb = dialogCheckboxes.nth(i);
            if (!(await cb.isChecked())) {
              await cb.check();
            }
          }
          if (cbCount === 0) {
            const rows = session.page.locator('text=/#\\d{4}|Sentinel/');
            const rowCount = Math.min(12, await rows.count());
            for (let i = 0; i < rowCount; i += 1) {
              await rows.nth(i).click();
            }
          }
        }
      }

      const outDirInput = session.page
        .locator('input[placeholder*="导出目录"], input[placeholder*="输出目录"], input[placeholder*="目录"], input[placeholder*="路径"]')
        .first();
      const pickDirBtn = session.page
        .locator('button:has-text("选择导出目录"), button:has-text("选择目录"), button:has-text("选择路径"), button:has-text("浏览")')
        .first();
      if ((await outDirInput.count()) > 0) {
        const curVal = await outDirInput.inputValue();
        if (!curVal.trim()) {
          if (await outDirInput.isEditable()) {
            await outDirInput.fill('D:\\synthetic\\exports\\t3_11');
          } else if ((await pickDirBtn.count()) > 0) {
            await pickDirBtn.click();
            await session.page.waitForTimeout(80);
          }
        }
      } else if ((await pickDirBtn.count()) > 0) {
        await pickDirBtn.click();
        await session.page.waitForTimeout(80);
      }

      const exportBtn = await locateExportBtn(session.page);
      assert((await exportBtn.count()) > 0, 'ExportInspector must expose an export trigger button');

      const started = performance.now();
      await exportBtn.click();

      const cancelBtn = await locateCancelBtn(session.page, 2500);
      await cancelBtn.waitFor({ state: 'visible', timeout: 2500 });
      await cancelBtn.click();

      const deadline = Date.now() + 3000;
      let cancelResult = { history: [], calls: [] };
      while (Date.now() < deadline) {
        cancelResult = await session.page.evaluate(async () => {
          const history = await window.__TAURI_INTERNALS__.invoke('get_export_history', {});
          const calls = (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd);
          return { history, calls };
        });
        if (
          cancelResult.calls.includes('cancel_active_task') &&
          Array.isArray(cancelResult.history) &&
          cancelResult.history.length > 0
        ) {
          break;
        }
        await session.page.waitForTimeout(25);
      }
      const elapsedMs = performance.now() - started;

      assert(cancelResult.calls.includes('start_export_task'), 'UI export button must invoke start_export_task');
      assert(cancelResult.calls.includes('cancel_active_task'), 'UI cancel button must invoke cancel_active_task');
      const summary = cancelResult.history[0];
      assert(summary, 'Cancelled export must record an ExportRunSummary in history');
      assert.equal(summary.status, 'cancelled');
      assert(summary.exported_dialogs < summary.total_dialogs, 'Cancelled export must stop early');
      assert(elapsedMs < 3000, `Cancel + completion took ${elapsedMs.toFixed(1)} ms (>= 3000 ms)`);
      assert.equal(validateExportRunSummary(summary), true);
      assert.deepEqual(session.consoleErrors, []);
      assert.deepEqual(session.pageErrors, []);
    });
  });

  test('T3-12 [F6,F10,F12] ProxyEnable=0 Direct/TUN + metadata_only export + negative timezone offset formatting', async () => {
    readProductFile('src-tauri/src/telegram/proxy.rs');
    readProductFile('src-tauri/src/telegram/exporter.rs');
    readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_12_proxy_disabled_direct_metadata_only_and_negative_tz', {
      testTarget: 'e2e_scenario_probes',
    });

    await withTempDir('t3-12-bundle', async (dir) => {
      const meta = runBundleProbe(dir, ['--tz-offset', '-300']);
      const summary = JSON.parse(fs.readFileSync(meta.summary_path, 'utf8'));
      assert.equal(validateSummaryJson(summary), true);
      assert.equal(summary.timezone_label, 'UTC-05:00');
      assert.equal(summary.timezone_offset_minutes, -300);

      for (const d of meta.dialogs) {
        const manifest = JSON.parse(fs.readFileSync(d.manifest_path, 'utf8'));
        const chatMd = fs.readFileSync(d.markdown_path, 'utf8');
        const jsonl = fs.readFileSync(d.jsonl_path, 'utf8');
        assert.equal(validateManifestJson(manifest), true);
        assert.equal(validateChatMarkdown(chatMd), true);
        assert.equal(validateMessagesJsonl(jsonl), true);
        assert(chatMd.includes('UTC-05:00'), 'chat.md must display UTC-05:00');
        assert(jsonl.includes('-05:00'), 'messages.jsonl must use -05:00 ISO offset');
      }
    });
  });

  test('T3-13 [F6,F8,F13] Client settings update (display_name, socks5://, auto_restart=false) + SQLite persistence + UI reload', async () => {
    readProductFile('src-tauri/src/commands.rs');
    assertM5UiReady();

    runCargoTestFilter(RUST_HARNESS_DIR, 't3_13_client_settings_persistence_roundtrip', {
      testTarget: 'e2e_scenario_probes',
    });

    const dataset = generateSyntheticDialogs(20);
    await withBuiltViteApp({ mockState: { clients: dataset.clients, dialogs: dataset.dialogs } }, async (session) => {
      await session.page.getByText('桌面客户端 Alpha').first().click();
      await session.page.waitForTimeout(80);

      const settingsBtn = session.page
        .locator('button[aria-label*="设置"], button[title*="设置"], button:has-text("设置"), button:has-text("配置"), button:has-text("编辑")')
        .first();
      assert((await settingsBtn.count()) > 0, 'Sidebar must expose a ClientSettingsModal trigger button');
      await settingsBtn.click();

      const modal = session.page.locator('[role="dialog"]').first();
      await modal.waitFor({ state: 'visible', timeout: 3000 });

      const nameInput = modal
        .locator('input:not([type="checkbox"]):not([type="radio"]):not([type="password"])')
        .first();
      assert((await nameInput.count()) > 0, 'ClientSettingsModal must expose display_name input');
      await nameInput.fill('工作站客户端 Alpha');

      const proxySelect = modal.locator('select').first();
      if ((await proxySelect.count()) > 0) {
        await proxySelect.selectOption('custom');
      } else {
        const customRadioOrBtn = modal
          .locator('input[value="custom"], button:has-text("自定义"), label:has-text("自定义")')
          .first();
        assert((await customRadioOrBtn.count()) > 0, 'ClientSettingsModal must expose custom proxy mode control');
        await customRadioOrBtn.click();
      }

      const proxyUrlInput = modal
        .locator('input[placeholder*="socks5"], input[placeholder*="代理"], input[placeholder*="://"], input[type="url"]')
        .first();
      if ((await proxyUrlInput.count()) > 0) {
        await proxyUrlInput.fill('socks5://127.0.0.1:1080');
      } else {
        const textInputs = modal.locator('input:not([type="checkbox"]):not([type="radio"]):not([type="password"])');
        assert((await textInputs.count()) >= 2, 'ClientSettingsModal must expose custom proxy URL input');
        await textInputs.nth(1).fill('socks5://127.0.0.1:1080');
      }

      const autoRestartCb = modal.locator('input[type="checkbox"]').first();
      if ((await autoRestartCb.count()) > 0) {
        if (await autoRestartCb.isChecked()) {
          await autoRestartCb.uncheck();
        }
      } else {
        const autoRestartSwitch = modal.locator('[role="switch"][aria-checked="true"]').first();
        if ((await autoRestartSwitch.count()) > 0) {
          await autoRestartSwitch.click();
        }
      }

      const saveBtn = modal
        .locator('button[type="submit"], button:has-text("保存"), button:has-text("确定"), button:has-text("应用")')
        .first();
      assert((await saveBtn.count()) > 0, 'ClientSettingsModal must expose a save button');
      await saveBtn.click();

      await modal.waitFor({ state: 'hidden', timeout: 3000 });
      await session.page.waitForFunction(
        () => (window.__TAURI_MOCK_CALLS__ || []).some((c) => c.cmd === 'update_client_settings'),
        null,
        { timeout: 2500 },
      );

      // Trigger real UI store reload via Sidebar "扫描" button rather than calling invoke directly
      const initialScanCount = await session.page.evaluate(
        () => (window.__TAURI_MOCK_CALLS__ || []).filter((c) => c.cmd === 'scan_local_clients').length,
      );
      await session.page.locator('aside button:has-text("扫描")').first().click();
      await session.page.waitForFunction(
        (prevCount) =>
          (window.__TAURI_MOCK_CALLS__ || []).filter((c) => c.cmd === 'scan_local_clients').length > prevCount,
        initialScanCount,
        { timeout: 2500 },
      );

      const reloadedCard = session.page
        .locator('aside div.rounded-xl')
        .filter({ hasText: '工作站客户端 Alpha' })
        .first();
      await reloadedCard.waitFor({ state: 'visible', timeout: 2500 });
      const cardText = await reloadedCard.innerText();
      assert(cardText.includes('工作站客户端 Alpha'), 'Reloaded Sidebar must render updated display_name');
      assert(cardText.includes('自定义代理'), 'Reloaded Sidebar must render custom proxy label');

      // Re-open ClientSettingsModal after reload to verify all persisted settings survived
      await reloadedCard.locator('button[aria-label="设置"]').click();
      await modal.waitFor({ state: 'visible', timeout: 2500 });
      assert.equal(await modal.locator('#client-display-name').inputValue(), '工作站客户端 Alpha');
      assert.equal(await modal.locator('#client-proxy-mode').inputValue(), 'custom');
      assert.equal(await modal.locator('#client-custom-proxy-url').inputValue(), 'socks5://127.0.0.1:1080');
      assert.equal(await modal.locator('input[type="checkbox"]').first().isChecked(), false);
      await modal.locator('button:has-text("取消")').click();
      await modal.waitFor({ state: 'hidden', timeout: 2500 });

      const updateCalls = await session.page.evaluate(() =>
        (window.__TAURI_MOCK_CALLS__ || []).filter((c) => c.cmd === 'update_client_settings'),
      );
      assert(updateCalls.length >= 1, 'ClientSettingsModal save must invoke update_client_settings');
      assert.deepEqual(session.consoleErrors, []);
      assert.deepEqual(session.pageErrors, []);
    });
  });

  test('T3-14 [F8,F13] Rendered UI (light, 1024x680) + 5,000 virtualized dialogs + folder & keyword filter + ExportInspector trigger', async () => {
    assertM5UiReady();
    const dataset = generateSyntheticDialogs(5000);

    await withBuiltViteApp(
      {
        viewport: { width: 1024, height: 680 },
        colorScheme: 'light',
        mockState: { clients: dataset.clients, dialogs: dataset.dialogs },
      },
      async (session) => {
        const folderSelect = session.page.locator('select[aria-label="按文件夹筛选"]');
        assert((await folderSelect.count()) > 0, 'DialogListPane must expose folder filter select');
        await folderSelect.selectOption('项目归档');
        await session.page.waitForFunction(() => {
          const txt = document.body.innerText || '';
          return txt.includes('项目讨论群 Alpha-Sentinel') && !txt.includes('研发同步群 Beta-Sentinel');
        }, null, { timeout: 2500 });

        const searchInput = session.page
          .locator('input[type="search"], input[placeholder*="搜索"], input[placeholder*="关键词"], input[placeholder*="筛选"]')
          .first();
        assert((await searchInput.count()) > 0, 'DialogListPane must provide a keyword search input');
        await searchInput.fill('Alpha-Sentinel');
        await session.page.waitForFunction(() => {
          const txt = document.body.innerText || '';
          return (
            txt.includes('共 1 个会话') &&
            txt.includes('项目讨论群 Alpha-Sentinel') &&
            !txt.includes('研发同步群 Beta-Sentinel')
          );
        }, null, { timeout: 2500 });

        await session.page.getByText('项目讨论群 Alpha-Sentinel').first().click();
        await checkDialogRowCheckbox(session.page, '项目讨论群 Alpha-Sentinel');

        const outDirInput = session.page
          .locator('input[placeholder*="导出目录"], input[placeholder*="输出目录"], input[placeholder*="目录"], input[placeholder*="路径"]')
          .first();
        const pickDirBtn = session.page
          .locator('button:has-text("选择导出目录"), button:has-text("选择目录"), button:has-text("选择路径"), button:has-text("浏览")')
          .first();
        if ((await outDirInput.count()) > 0) {
          const curVal = await outDirInput.inputValue();
          if (!curVal.trim()) {
            if (await outDirInput.isEditable()) {
              await outDirInput.fill('D:\\synthetic\\exports\\t3_14');
            } else if ((await pickDirBtn.count()) > 0) {
              await pickDirBtn.click();
              await session.page.waitForTimeout(80);
            }
          }
        } else if ((await pickDirBtn.count()) > 0) {
          await pickDirBtn.click();
          await session.page.waitForTimeout(80);
        }

        const exportBtn = await locateExportBtn(session.page);
        assert((await exportBtn.count()) > 0, 'ExportInspector must expose export trigger button');
        assert(await exportBtn.isEnabled(), 'Export trigger button must be enabled after selecting target and output directory');
        await exportBtn.click();
        await session.page.waitForFunction(
          () => (window.__TAURI_MOCK_CALLS__ || []).some((c) => c.cmd === 'start_export_task'),
          null,
          { timeout: 3000 },
        );

        const calls = await session.page.evaluate(() =>
          (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd),
        );
        assert(
          calls.includes('query_cached_dialogs') && calls.includes('start_export_task'),
          `Expected UI interactions to invoke both query_cached_dialogs and start_export_task, got: ${JSON.stringify(calls)}`,
        );
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T3-15 [F3,F11,F13] Rendered UI (dark, 1440x900) + PasscodeModal + live Channel progress + HistoryView switch', async () => {
    assertM5UiReady();
    const dataset = generateSyntheticDialogs(40);
    dataset.clients[1].passcode_locked = true;
    dataset.clients[1].passcode_unlocked = false;

    await withBuiltViteApp(
      {
        viewport: { width: 1440, height: 900 },
        colorScheme: 'dark',
        mockState: {
          clients: dataset.clients,
          dialogs: dataset.dialogs,
          passcodes: { client_beta: 'secret-pass' },
        },
      },
      async (session) => {
        await ensureAndVerifyDarkTheme(session.page);

        const unlockBtn = session.page
          .locator('button:has-text("解锁"), button[title*="解锁"], button[aria-label*="解锁"]')
          .first();
        if ((await unlockBtn.count()) > 0) {
          await unlockBtn.click();
        } else {
          await session.page.getByText('桌面客户端 Beta').first().click();
        }

        const pwd = session.page.locator('input[type="password"]').first();
        await pwd.waitFor({ state: 'visible', timeout: 3000 });
        await pwd.fill('secret-pass');
        await pwd.press('Enter');
        await pwd.waitFor({ state: 'hidden', timeout: 3000 });

        await session.page.getByText('项目讨论群 Alpha-Sentinel').first().click();
        await checkDialogRowCheckbox(session.page, '项目讨论群 Alpha-Sentinel');

        const outDirInput = session.page
          .locator('input[placeholder*="导出目录"], input[placeholder*="输出目录"], input[placeholder*="目录"], input[placeholder*="路径"]')
          .first();
        const pickDirBtn = session.page
          .locator('button:has-text("选择导出目录"), button:has-text("选择目录"), button:has-text("选择路径"), button:has-text("浏览")')
          .first();
        if ((await outDirInput.count()) > 0) {
          const curVal = await outDirInput.inputValue();
          if (!curVal.trim()) {
            if (await outDirInput.isEditable()) {
              await outDirInput.fill('D:\\synthetic\\exports\\t3_15');
            } else if ((await pickDirBtn.count()) > 0) {
              await pickDirBtn.click();
              await session.page.waitForTimeout(80);
            }
          }
        } else if ((await pickDirBtn.count()) > 0) {
          await pickDirBtn.click();
          await session.page.waitForTimeout(80);
        }

        const exportBtn = await locateExportBtn(session.page);
        assert((await exportBtn.count()) > 0, 'ExportInspector must expose an export trigger button');
        assert(await exportBtn.isEnabled(), 'Export trigger button must be enabled to exercise live Channel progress');
        await exportBtn.click();

        await session.page.waitForFunction(() => {
          const calls = (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd);
          const text = document.body.innerText || '';
          const invoked = calls.includes('start_export_task');
          const hasFeedback = /(正在|进度|完成|已导出|completed|100%)/i.test(text);
          return invoked && hasFeedback;
        }, null, { timeout: 3000 });

        const exportDeadline = Date.now() + 10000;
        let historySeenAt = null;
        let exportCompleted = false;
        while (Date.now() < exportDeadline) {
          const poll = await session.page.evaluate(async () => {
            const calls = window.__TAURI_MOCK_CALLS__ || [];
            const probeIdx = calls.length;
            const pending = window.__TAURI_INTERNALS__.invoke('get_export_history', {});
            if (calls[probeIdx]?.cmd === 'get_export_history') {
              calls.splice(probeIdx, 1);
            }
            const history = await pending;
            const text = document.body.innerText || '';
            return {
              hasHistory: Array.isArray(history) && history.length > 0,
              hasCompletedText: /(已完成|完成|已导出|completed|100%)/i.test(text),
            };
          });
          if (poll.hasHistory) {
            if (historySeenAt === null) historySeenAt = Date.now();
            if (poll.hasCompletedText || Date.now() - historySeenAt >= 120) {
              exportCompleted = true;
              break;
            }
          }
          await session.page.waitForTimeout(50);
        }
        assert(exportCompleted, 'T3-15 export task must finish and record an entry in exportHistory within 10s');

        const historyBtn = session.page
          .locator('button:has-text("导出历史"), button:has-text("历史记录"), button:has-text("历史")')
          .first();
        assert((await historyBtn.count()) > 0, 'HistoryView navigation control must exist');
        await historyBtn.click();
        await session.page.waitForTimeout(150);

        const state = await session.page.evaluate(() => ({
          calls: (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd),
          text: document.body.innerText || '',
        }));
        assert(state.calls.includes('unlock_client_passcode'), 'Expected unlock_client_passcode call');
        assert(
          state.calls.includes('start_export_task'),
          'Expected start_export_task call for live Channel progress and exportHistory recording',
        );
        assert(state.calls.includes('get_export_history'), 'Expected get_export_history call');
        assert(
          /(已完成|completed|run_|exports|selected_dir)/.test(state.text) && !/暂无导出历史/.test(state.text),
          `HistoryView must render recorded export runs, got: ${state.text.slice(0, 300)}`,
        );
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T3-16 [F12,F14] Full bundle schema (summary/manifest/chat.md/messages.jsonl/media) + R5 repo hygiene', async () => {
    readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    runCargoTestFilter(srcTauriDir(), 'agent_bundle');

    await withTempDir('t3-16-bundle', async (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      const summaryText = fs.readFileSync(meta.summary_path, 'utf8');
      assertR5Neutral(summaryText, 'bundle summary.json');
      const summary = JSON.parse(summaryText);
      assert.equal(validateSummaryJson(summary), true);

      for (const d of meta.dialogs) {
        const manifestText = fs.readFileSync(d.manifest_path, 'utf8');
        const chatMd = fs.readFileSync(d.markdown_path, 'utf8');
        const messagesJsonl = fs.readFileSync(d.jsonl_path, 'utf8');
        assertR5Neutral(manifestText, 'bundle manifest.json');
        assertR5Neutral(chatMd, 'bundle chat.md');
        assertR5Neutral(messagesJsonl, 'bundle messages.jsonl');
        assert.equal(validateManifestJson(JSON.parse(manifestText)), true);
        assert.equal(validateChatMarkdown(chatMd), true);
        assert.equal(validateMessagesJsonl(messagesJsonl), true);
        for (const m of d.media_files) {
          assert.equal(
            validateWindowsSafePath(`${d.rel_path}/${m}`, meta.bundle_root).valid,
            true,
          );
          assert.equal(fs.existsSync(path.join(meta.bundle_root, d.rel_path, m)), true);
        }
      }
    });

    const binaryExts = new Set([
      '.png', '.ico', '.icns', '.jpg', '.jpeg', '.webp', '.gif', '.woff', '.woff2',
      '.ttf', '.eot', '.exe', '.dll', '.pdb', '.zip', '.db', '.db-shm', '.db-wal',
    ]);
    const pemRe = new RegExp(['-----BEGIN', '(?:[A-Z0-9-]+ )?PRIVATE KEY-----'].join(' '));
    const hexKeyRe = /[0-9a-fA-F]{512,}/;
    const dataImageUriRe = /data:image\/[a-zA-Z0-9+.-]+;base64,[A-Za-z0-9+\/_=-]+/g;
    const base64BlockRe = /[A-Za-z0-9+\/_-]{340,}={0,2}/;

    const trackedOut = execFileSync('git', ['-C', WORKSPACE_ROOT, 'ls-files', '-z'], {
      encoding: 'utf8',
      maxBuffer: 32 * 1024 * 1024,
    });
    const tracked = trackedOut.split('\0').filter(Boolean);
    assert(tracked.length >= 10, `git ls-files must return >= 10 tracked files, got ${tracked.length}`);

    const walkFiles = (relDir) => {
      const root = path.join(WORKSPACE_ROOT, relDir);
      if (!fs.existsSync(root)) return [];
      const out = [];
      const visit = (dir) => {
        for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
          if (entry.name === 'node_modules' || entry.name === 'target' || entry.name === '.artifacts') continue;
          const full = path.join(dir, entry.name);
          if (entry.isDirectory()) visit(full);
          else if (entry.isFile()) out.push(path.relative(WORKSPACE_ROOT, full));
        }
      };
      visit(root);
      return out;
    };

    const scanTargets = new Set([
      ...tracked,
      ...walkFiles('src-tauri/src'),
      ...walkFiles('src'),
      ...walkFiles('tests'),
    ]);
    let scannedCount = 0;
    for (const rel of scanTargets) {
      if (binaryExts.has(path.extname(rel).toLowerCase())) continue;
      const abs = path.join(WORKSPACE_ROOT, rel);
      if (!fs.existsSync(abs)) continue;
      const buf = fs.readFileSync(abs);
      if (buf.includes(0)) continue;
      const text = buf.toString('utf8');
      assertR5Neutral(text, rel);
      assert(!hexKeyRe.test(text), `512+ hex auth key pattern found in ${rel}`);
      assert(!pemRe.test(text), `PEM private key header found in ${rel}`);
      assert(
        !base64BlockRe.test(text.replace(dataImageUriRe, 'data:image/stripped')),
        `340+ base64 key block found in ${rel}`,
      );
      scannedCount += 1;
    }
    assert(scannedCount >= 10, `Expected >= 10 scanned text files, got ${scannedCount}`);

    const metaRes = spawnSync(
      'git',
      ['-C', WORKSPACE_ROOT, 'log', '--all', '--format=%H%n%an <%ae>%n%cn <%ce>%n%s%n%b'],
      { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024, windowsHide: true },
    );
    assert.equal(metaRes.status, 0, `git log metadata failed: ${metaRes.stderr}`);
    assertR5Neutral(metaRes.stdout, 'git commit metadata');

    const gitRes = spawnSync(
      'git',
      ['-C', WORKSPACE_ROOT, 'log', '--all', '-p', '--', ':!*.png', ':!*.ico', ':!*.icns'],
      { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, windowsHide: true },
    );
    assert.equal(gitRes.status, 0, `git log --all -p failed: ${gitRes.stderr}`);
    assert(gitRes.stdout.length > 0, 'git log --all -p output must be non-empty');
    assertR5Neutral(gitRes.stdout, 'git log --all -p');
    assert(!hexKeyRe.test(gitRes.stdout), '512+ hex auth key found in git log --all -p');
    assert(!pemRe.test(gitRes.stdout), 'PEM private key header found in git log --all -p');
    assert(
      !base64BlockRe.test(gitRes.stdout.replace(dataImageUriRe, 'data:image/stripped')),
      '340+ base64 key block found in git log --all -p',
    );
  });
}
