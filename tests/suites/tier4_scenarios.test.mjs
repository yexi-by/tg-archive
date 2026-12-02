import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';
import { launchBrowserSession } from '../helpers/browser.mjs';
import {
  ARTIFACTS_DIR,
  CHAT_TYPES,
  MEDIA_POLICIES,
  TESTS_DIR,
  WORKSPACE_ROOT,
  assertNotRealTdataPath,
  assertR5Neutral,
  cleanupArtifactsIfEmpty,
  generateSyntheticDialogs,
  withTempDir,
} from '../helpers/fixtures.mjs';
import {
  runBundleProbe,
  runCargoTestFilter,
  runRustHarnessTest,
  runWorkspaceCommand,
} from '../helpers/proc_proxy.mjs';
import {
  assertNoSecretFields,
  validateChatMarkdown,
  validateManifestJson,
  validateMessagesJsonl,
  validateSummaryJson,
  validateWindowsSafePath,
} from '../helpers/schema_validator.mjs';
import { injectTauriMock } from '../helpers/tauri_mock.mjs';

export const SUITE_CASES = Object.freeze([
  { id: 'T4-S1', tier: 4, feature: 'F1,F13,F14', description: 'Cold-start build & toolchain gate (cargo test, clippy -D warnings, tsc, pnpm build, tauri build --debug --no-bundle)' },
  { id: 'T4-S2', tier: 4, feature: 'F7,F8,F13', description: 'Synthetic 5,000-dialog SQLite <100ms multi-criteria filtering + virtualized UI scroll/filter' },
  { id: 'T4-S3', tier: 4, feature: 'F13', description: 'Rendered UI 4-matrix layout & theme verification (1024x680 & 1440x900, Light & Dark)' },
  { id: 'T4-S4', tier: 4, feature: 'F9,F10,F12', description: 'End-to-end export bundle schema validation & Windows reserved-name/MAX_PATH safety' },
  { id: 'T4-S5', tier: 4, feature: 'F4,F5,F6,F11', description: 'Multi-client discovery + HTTP CONNECT/SOCKS5 relay + isolated process guard + <3s cancel relaunch' },
  { id: 'T4-S6', tier: 4, feature: 'F2,F3,F14', description: 'Passcode-locked tdata in-memory unlock/lock lifecycle + zero disk/browser secret leakage' },
  { id: 'T4-S7', tier: 4, feature: 'F12,F14', description: 'Repository-wide + git log --all -p de-identification, secret, and personal-path hygiene scan' },
  { id: 'T4-S8', tier: 4, feature: 'F2-F14', description: 'Live read-only %APPDATA%\\Telegram Desktop\\tdata safety gate & post-test cleanup validator' },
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

if (process.env.TG_ARCHIVE_E2E_LIST_ONLY !== '1') {
  test('T4-S1 [F1,F13,F14] Cold-start build & toolchain gate (cargo test, clippy -D warnings, tsc, pnpm build, tauri build --debug --no-bundle)', () => {
    const tauriDir = srcTauriDir();
    const testRes = runCargoTestFilter(tauriDir, null, { timeoutMs: 300_000 });
    assert(
      testRes.totalPassed >= 99,
      `src-tauri cargo test must pass >= 99 tests, got ${testRes.totalPassed}`,
    );

    const clippy = runWorkspaceCommand('cargo', ['clippy', '--all-targets', '--', '-D', 'warnings'], {
      cwd: tauriDir,
      timeoutMs: 300_000,
    });
    assert.equal(clippy.status, 0, `cargo clippy failed:\n${clippy.stdout}\n${clippy.stderr}`);

    const harnessClippy = runWorkspaceCommand(
      'cargo',
      ['clippy', '--manifest-path', 'tests/rust_harness/Cargo.toml', '--all-targets', '--', '-D', 'warnings'],
      { cwd: WORKSPACE_ROOT, timeoutMs: 300_000 },
    );
    assert.equal(
      harnessClippy.status,
      0,
      `rust_harness cargo clippy failed:\n${harnessClippy.stdout}\n${harnessClippy.stderr}`,
    );

    const harnessTest = runWorkspaceCommand(
      'cargo',
      ['test', '--manifest-path', 'tests/rust_harness/Cargo.toml', '--all-targets'],
      { cwd: WORKSPACE_ROOT, timeoutMs: 600_000 },
    );
    const harnessCombined = `${harnessTest.stdout}\n${harnessTest.stderr}`;
    assert.equal(
      harnessTest.status,
      0,
      `rust_harness cargo test --all-targets failed:\n${harnessCombined.slice(-2000)}`,
    );
    let harnessPassed = 0;
    let harnessFailed = 0;
    const resultRe = /test result:\s*ok\.\s*(\d+)\s+passed;\s*(\d+)\s+failed/g;
    let m;
    while ((m = resultRe.exec(harnessCombined)) !== null) {
      harnessPassed += Number.parseInt(m[1], 10);
      harnessFailed += Number.parseInt(m[2], 10);
    }
    assert(
      harnessPassed > 0 && harnessFailed === 0,
      `rust_harness cargo test --all-targets must pass > 0 with 0 failures (passed=${harnessPassed}, failed=${harnessFailed})`,
    );

    const tsc = runWorkspaceCommand('pnpm', ['exec', 'tsc', '--noEmit'], {
      cwd: WORKSPACE_ROOT,
      timeoutMs: 180_000,
    });
    assert.equal(tsc.status, 0, `pnpm exec tsc --noEmit failed:\n${tsc.stdout}\n${tsc.stderr}`);

    const build = runWorkspaceCommand('pnpm', ['build'], {
      cwd: WORKSPACE_ROOT,
      timeoutMs: 180_000,
    });
    assert.equal(build.status, 0, `pnpm build failed:\n${build.stdout}\n${build.stderr}`);
    const distHtml = path.join(WORKSPACE_ROOT, 'dist', 'index.html');
    assert(fs.existsSync(distHtml) && fs.statSync(distHtml).size > 0, 'dist/index.html must be emitted');

    const tauriBuild = runWorkspaceCommand('pnpm', ['tauri', 'build', '--debug', '--no-bundle'], {
      cwd: WORKSPACE_ROOT,
      timeoutMs: 600_000,
    });
    assert.equal(
      tauriBuild.status,
      0,
      `pnpm tauri build --debug --no-bundle failed:\n${tauriBuild.stdout}\n${tauriBuild.stderr}`,
    );

    const debugExe = path.join(WORKSPACE_ROOT, 'src-tauri', 'target', 'debug', 'tg-archive.exe');
    assert(fs.existsSync(debugExe) && fs.statSync(debugExe).size > 0, `Expected debug binary at ${debugExe}`);
  });

  test('T4-S2 [F7,F8,F13] Synthetic 5,000-dialog SQLite <100ms multi-criteria filtering + virtualized UI scroll/filter', async () => {
    runCargoTestFilter(RUST_HARNESS_DIR, 'scenario_s2_5k_multi_criteria_under_100ms', {
      testTarget: 'e2e_scenario_probes',
    });
    readProductFile('src-tauri/src/commands.rs');
    assertM5UiReady();

    const dataset = generateSyntheticDialogs(5000);
    await withBuiltViteApp(
      {
        viewport: { width: 1440, height: 900 },
        colorScheme: 'light',
        mockState: { clients: dataset.clients, dialogs: dataset.dialogs },
      },
      async (session) => {
        const beforeScroll = await session.page.evaluate(() => {
          const containers = Array.from(document.querySelectorAll('*')).filter((el) => {
            if (!(el instanceof HTMLElement)) return false;
            const s = getComputedStyle(el);
            return (s.overflowY === 'auto' || s.overflowY === 'scroll') && el.scrollHeight > 40000;
          });
          const scope = containers[0] || document.body;
          const cRect = scope.getBoundingClientRect();
          const rowRe = /#\d{4}|Alpha-Sentinel|Beta-Sentinel/;

          const findRowEls = () => {
            const dataIdx = Array.from(scope.querySelectorAll('[data-index]')).filter((el) => {
              if (!(el instanceof HTMLElement)) return false;
              const r = el.getBoundingClientRect();
              return r.width > 0 && r.height > 0 && rowRe.test(el.textContent || '');
            });
            if (dataIdx.length > 0) return dataIdx;
            const candidates = Array.from(
              scope.querySelectorAll('div, li, button, tr, [role="listitem"], [role="row"], [role="option"]'),
            ).filter((el) => {
              if (!(el instanceof HTMLElement)) return false;
              const r = el.getBoundingClientRect();
              const t = el.textContent || '';
              return r.width > 0 && r.height >= 16 && r.height <= 180 && t.length > 0 && t.length < 400 && rowRe.test(t);
            });
            const set = new Set(candidates);
            return candidates.filter((el) => {
              let p = el.parentElement;
              while (p && p !== scope) {
                if (set.has(p)) return false;
                p = p.parentElement;
              }
              return true;
            });
          };

          const rowEls = findRowEls();
          const visibleBefore = rowEls
            .filter((el) => {
              const r = el.getBoundingClientRect();
              return r.bottom >= cRect.top - 2 && r.top <= cRect.bottom + 2;
            })
            .map((el) => (el.innerText || el.textContent || '').trim())
            .filter(Boolean);

          return {
            containerCount: containers.length,
            scrollHeight: containers[0]?.scrollHeight || 0,
            rows: rowEls.length,
            visibleBefore,
          };
        });

        assert(beforeScroll.containerCount >= 1, 'Expected virtualized 5k scroll container');
        assert(beforeScroll.rows > 0 && beforeScroll.rows < 180, `Expected virtualized DOM rows < 180, got ${beforeScroll.rows}`);
        assert(beforeScroll.visibleBefore.length > 0, 'Expected visible rows before scrolling');

        const afterScroll = await session.page.evaluate(async () => {
          const container = Array.from(document.querySelectorAll('*')).find((el) => {
            if (!(el instanceof HTMLElement)) return false;
            const s = getComputedStyle(el);
            return (s.overflowY === 'auto' || s.overflowY === 'scroll') && el.scrollHeight > 40000;
          });
          container.scrollTop = Math.floor(container.scrollHeight / 2);
          container.dispatchEvent(new Event('scroll', { bubbles: true }));
          await new Promise((r) => setTimeout(r, 120));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

          const cRect = container.getBoundingClientRect();
          const rowRe = /#\d{4}|Alpha-Sentinel|Beta-Sentinel/;
          const dataIdx = Array.from(container.querySelectorAll('[data-index]')).filter((el) => {
            if (!(el instanceof HTMLElement)) return false;
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0 && rowRe.test(el.textContent || '');
          });
          let rowEls = dataIdx;
          if (rowEls.length === 0) {
            const candidates = Array.from(
              container.querySelectorAll('div, li, button, tr, [role="listitem"], [role="row"], [role="option"]'),
            ).filter((el) => {
              if (!(el instanceof HTMLElement)) return false;
              const r = el.getBoundingClientRect();
              const t = el.textContent || '';
              return r.width > 0 && r.height >= 16 && r.height <= 180 && t.length > 0 && t.length < 400 && rowRe.test(t);
            });
            const set = new Set(candidates);
            rowEls = candidates.filter((el) => {
              let p = el.parentElement;
              while (p && p !== container) {
                if (set.has(p)) return false;
                p = p.parentElement;
              }
              return true;
            });
          }

          const visibleAfter = rowEls
            .filter((el) => {
              const r = el.getBoundingClientRect();
              return r.bottom >= cRect.top - 2 && r.top <= cRect.bottom + 2;
            })
            .map((el) => (el.innerText || el.textContent || '').trim())
            .filter(Boolean);

          return {
            scrollTop: container.scrollTop,
            visibleAfter,
          };
        });
        assert(afterScroll.scrollTop > 1000, 'Scroll container scrollTop must advance');
        assert(afterScroll.visibleAfter.length > 0, 'Scrolled virtualized container must render visible mid-list items');
        assert(
          !afterScroll.visibleAfter.some((t) => t.includes('Alpha-Sentinel')),
          'Initial top item Alpha-Sentinel must no longer be visible after scrolling to midpoint',
        );
        assert.notEqual(
          afterScroll.visibleAfter[0],
          beforeScroll.visibleBefore[0],
          'Visible virtualized rows must update when scrolled to midpoint',
        );

        const searchInput = session.page
          .locator('input[type="search"], input[placeholder*="搜索"], input[placeholder*="关键词"], input[placeholder*="筛选"]')
          .first();
        assert((await searchInput.count()) > 0, 'DialogListPane search input required');
        const t0 = performance.now();
        await searchInput.fill('Alpha-Sentinel');
        await session.page.waitForFunction(() => {
          const txt = document.body.innerText || '';
          return txt.includes('项目讨论群 Alpha-Sentinel') && !txt.includes('研发同步群 Beta-Sentinel');
        }, null, { timeout: 2000 });
        const uiFilterMs = performance.now() - t0;
        assert(uiFilterMs < 1500, `UI filter roundtrip took ${uiFilterMs.toFixed(1)} ms`);
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T4-S3 [F13] Rendered UI 4-matrix layout & theme verification (1024x680 & 1440x900, Light & Dark)', async () => {
    assertM5UiReady();
    const dataset = generateSyntheticDialogs(100);
    const matrix = [
      { viewport: { width: 1024, height: 680 }, colorScheme: 'light' },
      { viewport: { width: 1024, height: 680 }, colorScheme: 'dark' },
      { viewport: { width: 1440, height: 900 }, colorScheme: 'light' },
      { viewport: { width: 1440, height: 900 }, colorScheme: 'dark' },
    ];

    for (const cfg of matrix) {
      await withBuiltViteApp(
        { ...cfg, mockState: { clients: dataset.clients, dialogs: dataset.dialogs } },
        async (session) => {
          if (cfg.colorScheme === 'dark') {
            const darkSwitchBtn = session.page
              .locator(
                'button:has-text("深色"), [role="radio"]:has-text("深色"), [role="tab"]:has-text("深色"), button[aria-label*="深色"], button[title*="深色"]',
              )
              .first();
            assert(
              (await darkSwitchBtn.count()) > 0,
              'Dark theme radio/button ("深色") must be present',
            );
            await darkSwitchBtn.click();
            await session.page.waitForTimeout(120);
            const appliedTheme = await session.page.evaluate(
              () => document.documentElement.dataset.theme || null,
            );
            assert.equal(
              appliedTheme,
              'dark',
              `Clicking "深色" must set document.documentElement.dataset.theme === "dark", got ${appliedTheme}`,
            );
          }

          const m = await session.page.evaluate(() => {
            const parseRgba = (css) => {
              const match = String(css || '').match(
                /rgba?\(\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)(?:\s*[,/]\s*(\d*(?:\.\d+)?))?\s*\)/i,
              );
              if (!match) return null;
              const a = match[4] !== undefined ? Number(match[4]) : 1;
              if (!Number.isFinite(a) || a <= 0.05) return null;
              return { r: Number(match[1]), g: Number(match[2]), b: Number(match[3]), a };
            };
            const compositeOver = (fg, bg) => [
              fg.r * fg.a + bg[0] * (1 - fg.a),
              fg.g * fg.a + bg[1] * (1 - fg.a),
              fg.b * fg.a + bg[2] * (1 - fg.a),
            ];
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
              const top = layers[layers.length - 1];
              if (top.a < 0.99) return null;
              let rgb = [top.r, top.g, top.b];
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
            const relLum = ([r, g, b]) => {
              const lin = [r, g, b].map((c) => {
                const s = c / 255;
                return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
              });
              return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
            };
            const contrastRatio = (c1, c2) => {
              const l1 = relLum(c1);
              const l2 = relLum(c2);
              return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
            };

            const findEl = (needle) => {
              const w = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
              const list = [];
              let n;
              while ((n = w.nextNode())) {
                if (!(n instanceof HTMLElement)) continue;
                const r = n.getBoundingClientRect();
                if (r.width > 0 && r.height > 0 && (n.innerText || '').includes(needle)) {
                  list.push({ el: n, area: r.width * r.height });
                }
              }
              list.sort((a, b) => a.area - b.area);
              return list[0]?.el || null;
            };

            const a1 = findEl('桌面客户端 Alpha');
            const a2 =
              findEl('项目讨论群 Alpha-Sentinel') ||
              document.querySelector('input[type="search"], input[placeholder*="搜索"], input[placeholder*="关键词"]');
            const visibleButtons = Array.from(document.querySelectorAll('button')).filter((b) => {
              const r = b.getBoundingClientRect();
              return r.width > 0 && r.height > 0;
            });
            const a3 =
              visibleButtons.find((b) => {
                const t = (b.innerText || '').trim();
                return !/历史|目录|路径/.test(t) && /^(开始导出|立即导出|Export)/i.test(t);
              }) ||
              findEl('图片与文档') ||
              findEl('媒体策略') ||
              visibleButtons.find((b) => {
                const t = (b.innerText || '').trim();
                return !/历史|目录|路径/.test(t) && /^(导出选中|导出)/i.test(t);
              }) ||
              visibleButtons.find((b) => {
                const t = (b.innerText || '').trim();
                return !/历史|目录|路径/.test(t) && /(导出|Export)/i.test(t);
              });

            const anc = (el) => {
              const arr = [];
              for (let c = el; c && c !== document.body; c = c.parentElement) arr.push(c);
              return arr;
            };
            let panes = null;
            if (a1 && a2 && a3) {
              const s2 = new Set(anc(a2));
              const s3 = new Set(anc(a3));
              const root = anc(a1).find((x) => s2.has(x) && s3.has(x));
              if (root) {
                const direct = (el) => {
                  let c = el;
                  while (c && c.parentElement !== root) c = c.parentElement;
                  return c;
                };
                const p1 = direct(a1);
                const p2 = direct(a2);
                const p3 = direct(a3);
                if (p1 && p2 && p3 && p1 !== p2 && p2 !== p3 && p1 !== p3) {
                  panes = [p1, p2, p3].map((p) => {
                    const r = p.getBoundingClientRect();
                    const pBg = resolveEffectiveBg(p);
                    const pFg = resolveEffectiveFg(p);
                    return {
                      left: r.left,
                      right: r.right,
                      width: r.width,
                      height: r.height,
                      lBg: pBg ? relLum(pBg) : null,
                      contrast: pBg && pFg ? contrastRatio(pBg, pFg) : null,
                    };
                  });
                }
              }
            }

            const isInVerticalScrollContainer = (el) => {
              if (el.closest('[data-index]')) return true;
              let cur = el.parentElement;
              while (cur && cur !== document.body && cur !== document.documentElement) {
                const st = getComputedStyle(cur);
                if (
                  (st.overflowY === 'auto' || st.overflowY === 'scroll') &&
                  cur.scrollHeight > cur.clientHeight + 1
                ) {
                  return true;
                }
                cur = cur.parentElement;
              }
              return false;
            };

            const clipped = Array.from(document.querySelectorAll('button, input, select'))
              .filter((el) => {
                const r = el.getBoundingClientRect();
                if (r.width === 0 || r.height === 0) return false;
                if (r.left < -1 || r.right > window.innerWidth + 1) return true;
                if (isInVerticalScrollContainer(el)) return false;
                return r.top < -1 || r.bottom > window.innerHeight + 1;
              })
              .map((el) => el.textContent?.trim() || el.tagName);

            const contentProbe = document.querySelector('main, #root > *, #root') || document.body;
            const bg = resolveEffectiveBg(contentProbe);
            const fg = resolveEffectiveFg(contentProbe);
            const lBg = bg ? relLum(bg) : null;
            const contrast = bg && fg ? contrastRatio(bg, fg) : null;

            return {
              hasPlaceholder: (document.body.innerText || '').includes('基础框架已就绪'),
              docScrollWidth: document.documentElement.scrollWidth,
              docClientWidth: document.documentElement.clientWidth,
              panes,
              clipped,
              lBg,
              contrast,
            };
          });

          const tag = `${cfg.viewport.width}x${cfg.viewport.height} (${cfg.colorScheme})`;
          assert(!m.hasPlaceholder, `${tag}: M1 placeholder still visible`);
          assert(m.docScrollWidth <= m.docClientWidth + 1, `${tag}: horizontal overflow`);
          assert(Array.isArray(m.panes) && m.panes.length === 3, `${tag}: 3-column layout missing`);
          assert(m.panes[0].right <= m.panes[1].left + 2 && m.panes[1].right <= m.panes[2].left + 2, `${tag}: overlapping panes`);
          assert.deepEqual(m.clipped, [], `${tag}: clipped controls ${JSON.stringify(m.clipped)}`);
          if (cfg.colorScheme === 'light') {
            assert(m.lBg !== null && m.lBg > 0.65, `${tag}: light luminance expected > 0.65, got ${m.lBg}`);
            for (let i = 0; i < 3; i += 1) {
              assert(m.panes[i].lBg !== null && m.panes[i].lBg > 0.65, `${tag}: pane[${i}] light luminance expected > 0.65, got ${m.panes[i].lBg}`);
              assert(m.panes[i].contrast >= 4.5, `${tag}: pane[${i}] WCAG contrast expected >= 4.5, got ${m.panes[i].contrast}`);
            }
          } else {
            assert(m.lBg !== null && m.lBg < 0.25, `${tag}: dark luminance expected < 0.25, got ${m.lBg}`);
            for (let i = 0; i < 3; i += 1) {
              assert(m.panes[i].lBg !== null && m.panes[i].lBg < 0.25, `${tag}: pane[${i}] dark luminance expected < 0.25, got ${m.panes[i].lBg}`);
              assert(m.panes[i].contrast >= 4.5, `${tag}: pane[${i}] WCAG contrast expected >= 4.5, got ${m.panes[i].contrast}`);
            }
          }
          assert(m.contrast >= 4.5, `${tag}: WCAG contrast expected >= 4.5, got ${m.contrast}`);
          assert.deepEqual(session.consoleErrors, []);
          assert.deepEqual(session.pageErrors, []);
        },
      );
    }
  });

  test('T4-S4 [F9,F10,F12] End-to-end export bundle schema validation & Windows reserved-name/MAX_PATH safety', async () => {
    readProductFile('src-tauri/src/telegram/exporter.rs');
    readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    runCargoTestFilter(srcTauriDir(), 'exporter');
    runCargoTestFilter(srcTauriDir(), 'agent_bundle');
    runCargoTestFilter(RUST_HARNESS_DIR, null, {
      testTarget: 'e2e_export_probes',
      timeoutMs: 300_000,
    });
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_09_watermark_monotonicity_and_run_history', {
      testTarget: 'e2e_scenario_probes',
    });

    await withTempDir('t4-s4', async (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      const summary = JSON.parse(fs.readFileSync(meta.summary_path, 'utf8'));
      assert.equal(validateSummaryJson(summary), true);

      for (const d of meta.dialogs) {
        const manifest = JSON.parse(fs.readFileSync(d.manifest_path, 'utf8'));
        const chatMd = fs.readFileSync(d.markdown_path, 'utf8');
        const jsonl = fs.readFileSync(d.jsonl_path, 'utf8');
        assert.equal(validateManifestJson(manifest), true);
        assert.equal(validateChatMarkdown(chatMd), true);
        assert.equal(validateMessagesJsonl(jsonl), true);
        assert.equal(
          validateWindowsSafePath(`${d.rel_path}/manifest.json`, meta.bundle_root).valid,
          true,
        );
        for (const m of d.media_files) {
          assert.equal(
            validateWindowsSafePath(`${d.rel_path}/${m}`, meta.bundle_root).valid,
            true,
          );
          assert.equal(fs.existsSync(path.join(meta.bundle_root, d.rel_path, m)), true);
        }
      }

      for (const badPath of ['CON', 'NUL.txt', 'COM1', 'LPT9', 'CON .txt', 'folder./file', 'file ', 'a'.repeat(260)]) {
        assert.equal(validateWindowsSafePath(badPath).valid, false, `Expected unsafe path rejection for "${badPath}"`);
      }
      assert.equal(validateWindowsSafePath('alice_100001001/chat_1000000/media/notes.pdf', dir).valid, true);
    });
  });

  test('T4-S5 [F4,F5,F6,F11] Multi-client discovery + HTTP CONNECT/SOCKS5 relay + isolated process guard + <3s cancel relaunch', async () => {
    readProductFile('src-tauri/src/discovery/scanner.rs');
    readProductFile('src-tauri/src/discovery/lnk.rs');
    readProductFile('src-tauri/src/discovery/process_guard.rs');
    readProductFile('src-tauri/src/telegram/proxy.rs');
    readProductFile('src-tauri/src/telegram/exporter.rs');
    readProductFile('src-tauri/src/commands.rs');

    runCargoTestFilter(srcTauriDir(), 'discovery');
    runCargoTestFilter(srcTauriDir(), 'process_guard');
    runCargoTestFilter(srcTauriDir(), 'proxy');
    runCargoTestFilter(srcTauriDir(), 'exporter');

    // Real tg_archive_lib integration probes (discovery, process guard isolation, HTTP CONNECT/SOCKS5 relay, <3s cancel relaunch)
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_01_multi_client_discovery_dedup_store_and_mutex', {
      testTarget: 'e2e_scenario_probes',
    });
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_03_workdir_process_guard_http_connect_and_raii_relaunch', {
      testTarget: 'e2e_scenario_probes',
    });
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_04_proxy_multiprotocol_relay_and_dialog_filters', {
      testTarget: 'e2e_scenario_probes',
    });
    runRustHarnessTest(TESTS_DIR, 'e2e_f5_process_guard_pid_isolation_and_raii_relaunch');
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_11_real_export_batch_cancel_raii_relaunch_under_3s_and_history', {
      testTarget: 'e2e_scenario_probes',
    });
    runCargoTestFilter(RUST_HARNESS_DIR, 'e2e_f11_process_guard_cancel_during_drain_relaunches_under_3s', {
      testTarget: 'e2e_export_probes',
    });

    assertM5UiReady();
    const dataset = generateSyntheticDialogs(25);
    await withBuiltViteApp({ mockState: { clients: dataset.clients, dialogs: dataset.dialogs } }, async (session) => {
      const selectAllBtn = session.page.locator('button:has-text("全选")').first();
      await selectAllBtn.waitFor({ state: 'visible', timeout: 3000 });
      await selectAllBtn.click();

      const outDirInput = session.page.locator('#export-output-dir');
      await outDirInput.waitFor({ state: 'visible', timeout: 3000 });
      await outDirInput.fill('D:\\synthetic\\exports\\t4_s5');

      const exportBtn = session.page.locator('button:has-text("开始导出")').first();
      await exportBtn.waitFor({ state: 'visible', timeout: 3000 });
      assert.equal(await exportBtn.isEnabled(), true, '开始导出 must be enabled after selecting targets and output dir');
      await exportBtn.click();

      const cancelBtn = session.page.locator('button:has-text("取消导出")').first();
      await cancelBtn.waitFor({ state: 'visible', timeout: 3000 });
      const cancelStarted = performance.now();
      await cancelBtn.click();

      await session.page.waitForFunction(
        () => (document.body.innerText || '').includes('导出已取消'),
        null,
        { timeout: 3000 },
      );
      await exportBtn.waitFor({ state: 'visible', timeout: 3000 });
      const cancelMs = performance.now() - cancelStarted;
      assert(cancelMs < 3000, `UI cancel relaunch latency exceeded 3000ms: ${cancelMs.toFixed(1)}ms`);

      const historyTab = session.page.locator('nav button:has-text("导出历史")').first();
      await historyTab.click();
      await session.page.waitForFunction(
        () => {
          const text = document.body.innerText || '';
          return text.includes('已取消') && text.includes('t4_s5');
        },
        null,
        { timeout: 3000 },
      );

      const calls = await session.page.evaluate(() =>
        (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd),
      );
      assert(calls.includes('start_export_task'), 'UI export button must invoke start_export_task');
      assert(calls.includes('cancel_active_task'), 'UI cancel button must invoke cancel_active_task');
      assert(calls.includes('get_export_history'), 'HistoryView must invoke get_export_history');
      assert.deepEqual(session.consoleErrors, []);
      assert.deepEqual(session.pageErrors, []);
    });
  });

  test('T4-S6 [F2,F3,F14] Passcode-locked tdata in-memory unlock/lock lifecycle + zero disk/browser secret leakage', async () => {
    readProductFile('src-tauri/src/telegram/tdata_bridge.rs');
    readProductFile('src-tauri/src/commands.rs');
    assertM5UiReady();
    runCargoTestFilter(srcTauriDir(), 'passcode');
    runRustHarnessTest(TESTS_DIR, 'e2e_f3_schema_has_zero_secret_columns_on_disk');
    runCargoTestFilter(RUST_HARNESS_DIR, 't4_s6_store_rejects_missing_client_and_keeps_zero_secrets', {
      testTarget: 'e2e_scenario_probes',
    });
    runCargoTestFilter(RUST_HARNESS_DIR, 't3_02_passcode_unlock_sync_guard_and_zeroization', {
      testTarget: 'e2e_scenario_probes',
    });

    const dataset = generateSyntheticDialogs(20);
    dataset.clients[1].passcode_locked = true;
    dataset.clients[1].passcode_unlocked = false;

    await withBuiltViteApp(
      {
        mockState: {
          clients: dataset.clients,
          dialogs: dataset.dialogs,
          passcodes: { client_beta: 's6-secret-pass' },
        },
      },
      async (session) => {
        const betaCard = session.page
          .locator('aside div.rounded-xl')
          .filter({ hasText: '桌面客户端 Beta' })
          .first();
        await betaCard.waitFor({ state: 'visible', timeout: 3000 });

        await betaCard.locator('button[aria-label="解锁"]').click();
        const modal = session.page.locator('[role="dialog"][aria-label="解锁本地密码"]');
        await modal.waitFor({ state: 'visible', timeout: 3000 });

        const pwd = modal.locator('input[type="password"]');
        await pwd.fill('wrong-s6-pass');
        await modal.locator('button[type="submit"]').click();
        await modal.locator('[role="alert"]').waitFor({ state: 'visible', timeout: 3000 });
        assert.equal(await modal.isVisible(), true, 'PasscodeModal must stay open on wrong passcode');

        await pwd.fill('s6-secret-pass');
        await modal.locator('button[type="submit"]').click();
        await modal.waitFor({ state: 'hidden', timeout: 3000 });

        const lockBtn = betaCard.locator('button[aria-label="锁定"]');
        await lockBtn.waitFor({ state: 'visible', timeout: 3000 });
        await lockBtn.click();
        await betaCard.locator('button[aria-label="解锁"]').waitFor({ state: 'visible', timeout: 3000 });

        const checks = await session.page.evaluate(() => {
          const allLocal = JSON.stringify(localStorage);
          const allSession = JSON.stringify(sessionStorage);
          const dom = document.body.innerText || '';
          const calls = (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd);
          return {
            inLocal: allLocal.includes('s6-secret-pass') || allLocal.includes('wrong-s6-pass'),
            inSession: allSession.includes('s6-secret-pass') || allSession.includes('wrong-s6-pass'),
            inDom: dom.includes('s6-secret-pass') || dom.includes('wrong-s6-pass'),
            calls,
          };
        });
        assert(checks.calls.includes('unlock_client_passcode'), 'Expected unlock_client_passcode call');
        assert(checks.calls.includes('lock_client_passcode'), 'Expected lock_client_passcode call');
        assert.equal(checks.inLocal, false, 'Passcode must not be stored in localStorage');
        assert.equal(checks.inSession, false, 'Passcode must not be stored in sessionStorage');
        assert.equal(checks.inDom, false, 'Plaintext passcode must not appear in rendered DOM');
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T4-S7 [F12,F14] Repository-wide + git log --all -p de-identification, secret, and personal-path hygiene scan', () => {
    const ls = spawnSync('git', ['ls-files', '--cached', '--others', '--exclude-standard', '-z'], {
      cwd: WORKSPACE_ROOT,
      encoding: 'buffer',
      windowsHide: true,
      maxBuffer: 32 * 1024 * 1024,
    });
    assert.equal(ls.status, 0, `git ls-files failed: ${ls.stderr?.toString('utf8')}`);
    const files = ls.stdout
      .toString('utf8')
      .split('\0')
      .filter(Boolean);

    const binaryOrLockRe = /\.(png|ico|icns|jpg|jpeg|webp|gif|woff2?|ttf|eot|exe|dll|pdb|db|sqlite|zip|bin|lock)$/i;
    const skipDirRe = /^(?:node_modules|target|dist|\.git|tests\/node_modules|tests\/\.artifacts|tests\/rust_harness\/target|src-tauri\/target)\//i;
    const pemRe = new RegExp(['-----BEGIN', '(?:[A-Z0-9-]+ )?PRIVATE KEY-----'].join(' '));
    const hexKeyRe = /[0-9a-fA-F]{512,}/;
    const dataImageUriRe = /data:image\/[a-zA-Z0-9+.-]+;base64,[A-Za-z0-9+\/_=-]+/g;
    const base64BlockRe = /[A-Za-z0-9+\/_-]{340,}={0,2}/;

    let scannedFiles = 0;
    for (const rel of files) {
      const normalized = rel.replace(/\\/g, '/');
      if (skipDirRe.test(normalized)) continue;
      if (binaryOrLockRe.test(normalized) || normalized === 'pnpm-lock.yaml' || normalized.endsWith('/Cargo.lock')) {
        continue;
      }
      const abs = path.join(WORKSPACE_ROOT, rel);
      if (!fs.existsSync(abs) || !fs.statSync(abs).isFile()) continue;
      const buf = fs.readFileSync(abs);
      if (buf.includes(0)) continue;
      const content = buf.toString('utf8');
      assertR5Neutral(content, `workspace:${normalized}`);
      assert(!hexKeyRe.test(content), `512+ hex auth key pattern found in ${normalized}`);
      assert(!pemRe.test(content), `PEM private key header found in ${normalized}`);
      assert(
        !base64BlockRe.test(content.replace(dataImageUriRe, 'data:image/stripped')),
        `340+ base64 key block found in ${normalized}`,
      );
      scannedFiles += 1;
    }
    assert(scannedFiles >= 10, `Expected >= 10 scanned repository files, got ${scannedFiles}`);

    const gitMeta = spawnSync(
      'git',
      ['log', '--all', '--format=%H%n%an <%ae>%n%cn <%ce>%n%s%n%b'],
      {
        cwd: WORKSPACE_ROOT,
        encoding: 'utf8',
        windowsHide: true,
        maxBuffer: 16 * 1024 * 1024,
      },
    );
    assert.equal(gitMeta.status, 0, `git log metadata failed: ${gitMeta.stderr}`);
    assertR5Neutral(gitMeta.stdout, 'git commit metadata');

    const gitLog = spawnSync(
      'git',
      ['log', '--all', '-p', '--no-color', '--', ':!*.png', ':!*.ico', ':!*.icns'],
      {
        cwd: WORKSPACE_ROOT,
        encoding: 'utf8',
        windowsHide: true,
        maxBuffer: 64 * 1024 * 1024,
      },
    );
    assert.equal(gitLog.status, 0, `git log --all -p failed: ${gitLog.stderr}`);
    assertR5Neutral(gitLog.stdout, 'git log --all -p');
    assert(!hexKeyRe.test(gitLog.stdout), '512+ hex auth key found in git log --all -p');
    assert(!pemRe.test(gitLog.stdout), 'PEM private key header found in git log --all -p');
    assert(
      !base64BlockRe.test(gitLog.stdout.replace(dataImageUriRe, 'data:image/stripped')),
      '340+ base64 key block found in git log --all -p',
    );

    assert.equal(fs.existsSync(ARTIFACTS_DIR), false, 'tests/.artifacts must not have leftover files');
    assert.equal(
      fs.existsSync(path.join(WORKSPACE_ROOT, 'exports')),
      false,
      'stray workspace exports/ directory must not exist',
    );
    const rootDbFiles = fs
      .readdirSync(WORKSPACE_ROOT)
      .filter((name) => /\.db(?:-(?:wal|shm))?$/i.test(name));
    assert.deepEqual(rootDbFiles, [], `stray *.db* files found in workspace root: ${JSON.stringify(rootDbFiles)}`);

    if (process.env.LOCALAPPDATA) {
      const localAppDir = path.join(process.env.LOCALAPPDATA, 'tg-archive');
      for (const dbFile of ['app.db', 'app.db-wal', 'app.db-shm']) {
        assert.equal(
          fs.existsSync(path.join(localAppDir, dbFile)),
          false,
          `Leftover local cache DB file must not exist: ${dbFile}`,
        );
      }
    }
  });

  test('T4-S8 [F2-F14] Live read-only %APPDATA%\\Telegram Desktop\\tdata safety gate & post-test cleanup validator', async (t) => {
    // Safety verification: assertNotRealTdataPath must block real tdata and allow synthetic paths
    const syntheticPath = path.join(TESTS_DIR, '.artifacts', 'synthetic_tdata_check');
    assertNotRealTdataPath(syntheticPath);
    if (process.env.APPDATA) {
      const realTdata = path.join(process.env.APPDATA, 'Telegram Desktop', 'tdata');
      assert.throws(() => assertNotRealTdataPath(realTdata), /Safety violation/);
    }

    // Verify read-only MTProto safety checklist in README.md
    const readme = readProductFile('README.md');
    for (const op of ['GetDialogs', 'GetDialogFilters', 'GetHistory', 'upload.getFile']) {
      assert(readme.includes(op), `README.md safety checklist must document read-only op ${op}`);
    }

    // Verify read-only MTProto implementation & absence of write operations across telegram/*.rs
    const telegramDir = path.join(WORKSPACE_ROOT, 'src-tauri', 'src', 'telegram');
    assert(fs.existsSync(telegramDir), 'Missing src-tauri/src/telegram directory');
    const tgSources = fs
      .readdirSync(telegramDir)
      .filter((f) => f.endsWith('.rs'))
      .map((f) => fs.readFileSync(path.join(telegramDir, f), 'utf8'))
      .join('\n');
    for (const forbiddenWrite of [
      'SendMessage',
      'DeleteMessages',
      'EditMessage',
      'CreateChat',
      'SendMedia',
      'ForwardMessages',
      'DeleteHistory',
      'ReadHistory',
      'CreateChannel',
      'LeaveChat',
      'EditChatTitle',
    ]) {
      assert(!tgSources.includes(forbiddenWrite), `Forbidden write MTProto call found: ${forbiddenWrite}`);
    }

    // Verify no leftover live-export artifacts or temp dirs exist in tests/.artifacts
    if (fs.existsSync(ARTIFACTS_DIR)) {
      const leftover = fs.readdirSync(ARTIFACTS_DIR).filter((name) => name.includes('live'));
      assert.deepEqual(leftover, [], `Found uncleaned live artifacts: ${JSON.stringify(leftover)}`);
    }

    if (process.env.TG_ARCHIVE_LIVE_TEST !== '1') {
      t.diagnostic(
        '[GATED/SKIPPED] Live %APPDATA%\\Telegram Desktop\\tdata execution is strictly gated behind TG_ARCHIVE_LIVE_TEST=1; verified safety guards, read-only checklist, and clean artifact state.',
      );
      return;
    }

    // Live mode (opt-in only via TG_ARCHIVE_LIVE_TEST=1): execute all 5 read-only ACs via live_probe
    const appData = process.env.APPDATA;
    assert(appData, 'APPDATA environment variable required for live test');
    const realTdata = path.join(appData, 'Telegram Desktop', 'tdata');
    const keyDatas = path.join(realTdata, 'key_datas');
    assert(fs.existsSync(keyDatas), 'Live tdata key_datas not found under APPDATA');

    const debugExe = path.join(WORKSPACE_ROOT, 'src-tauri', 'target', 'debug', 'tg-archive.exe');
    assert(fs.existsSync(debugExe), `Debug binary required at ${debugExe}`);

    const buildRes = runWorkspaceCommand(
      'cargo',
      ['build', '--manifest-path', path.join(RUST_HARNESS_DIR, 'Cargo.toml'), '--bin', 'live_probe'],
      { cwd: WORKSPACE_ROOT, cacheKey: `cargo-build-live_probe::${RUST_HARNESS_DIR}`, timeoutMs: 300_000 },
    );
    assert.equal(buildRes.status, 0, `cargo build --bin live_probe failed:\n${buildRes.stdout}\n${buildRes.stderr}`);

    const binName = process.platform === 'win32' ? 'live_probe.exe' : 'live_probe';
    const liveProbeBin = path.join(RUST_HARNESS_DIR, 'target', 'debug', binName);
    assert(fs.existsSync(liveProbeBin), `Built live_probe binary missing at ${liveProbeBin}`);

    const localAppDir = process.env.LOCALAPPDATA ? path.join(process.env.LOCALAPPDATA, 'tg-archive') : null;
    const localAppExistedBefore = Boolean(localAppDir && fs.existsSync(localAppDir));

    try {
      await withTempDir('live', async (workDir) => {
        const reportPath = path.join(workDir, 'live_report.json');
        const stdoutPath = path.join(workDir, 'live_stdout.log');
        const stderrPath = path.join(workDir, 'live_stderr.log');
        const outFd = fs.openSync(stdoutPath, 'w');
        const errFd = fs.openSync(stderrPath, 'w');
        let runRes;
        try {
          runRes = spawnSync(
            liveProbeBin,
            ['--work-dir', workDir, '--report-file', reportPath],
            {
              cwd: RUST_HARNESS_DIR,
              env: { ...process.env, TG_ARCHIVE_LIVE_TEST: '1' },
              stdio: ['ignore', outFd, errFd],
              timeout: 240_000,
              windowsHide: true,
            },
          );
        } finally {
          fs.closeSync(outFd);
          fs.closeSync(errFd);
        }
        const stderrText = fs.existsSync(stderrPath) ? fs.readFileSync(stderrPath, 'utf8') : '';
        assert.equal(
          runRes.status,
          0,
          `live_probe failed (exit ${runRes.status}): ${runRes.error?.message || ''}\n${stderrText}`,
        );

        const reportRaw = fs.existsSync(reportPath)
          ? fs.readFileSync(reportPath, 'utf8')
          : fs.readFileSync(stdoutPath, 'utf8');
        const summaryReport = JSON.parse(reportRaw.trim());
        assert.equal(summaryReport.ok, true);
        assert(summaryReport.ac1_accounts_discovered >= 1, 'AC 1: must discover >= 1 account');
        assert(summaryReport.ac2_post_sync_pids_count >= 1, 'AC 2: Telegram.exe must relaunch after sync');
        assert(summaryReport.ac2_post_export_pids_count >= 1, 'AC 2: Telegram.exe must relaunch after export');
        assert(summaryReport.ac2_post_cancel_pids_count >= 1, 'AC 2: Telegram.exe must relaunch after cancel');
        assert(
          summaryReport.ac2_post_accounts_intact >= summaryReport.ac1_accounts_discovered,
          'AC 2: accounts must stay logged in after close/relaunch',
        );
        assert(summaryReport.ac3_synced_dialogs_count >= 1, 'AC 3: must sync >= 1 active dialog');
        assert(summaryReport.ac3_cached_dialogs_count >= 1, 'AC 3: must cache dialogs in Store');
        assert.equal(summaryReport.ac4_exported_dialogs, 1, 'AC 4: must export 1 bounded dialog');
        assert(summaryReport.ac4_total_messages >= 1, 'AC 4: must export >= 1 message');
        assert.equal(summaryReport.ac4_bundle_valid, true, 'AC 4: live bundle must be valid');
        assert(
          summaryReport.ac5_cancel_elapsed_ms < 3000,
          `AC 5: cancel relaunch exceeded 3000ms (${summaryReport.ac5_cancel_elapsed_ms}ms)`,
        );
        assert.equal(summaryReport.ac5_relaunched_event, true, 'AC 5: ClientRestored relaunched event required');
        assert.equal(summaryReport.ac5_cancelled_run_recorded, true, 'AC 5: cancelled ExportRunSummary required');
        assert.equal(summaryReport.key_datas_unchanged, true, 'key_datas must remain untouched');

        // Validate live bundle schemas + Windows safe paths + zero secret fields WITHOUT assertR5Neutral and WITHOUT logging real chat/account text
        const bundleRoot = path.join(workDir, 'live_exports', summaryReport.ac4_bundle_dir_name);
        const summaryPath = path.join(bundleRoot, 'summary.json');
        assert.equal(fs.existsSync(summaryPath), true, 'AC 4: summary.json missing');

        const pemRe = new RegExp(['-----BEGIN', '(?:[A-Z0-9-]+ )?PRIVATE KEY-----'].join(' '));
        const hexKeyRe = /[0-9a-fA-F]{512,}/;
        const assertNoKeyLeaksOnly = (text, label) => {
          assert(!hexKeyRe.test(text), `512+ hex auth key leak detected in ${label}`);
          assert(!pemRe.test(text), `PEM private key header detected in ${label}`);
        };

        const summaryRaw = fs.readFileSync(summaryPath, 'utf8');
        assertNoKeyLeaksOnly(summaryRaw, 'live summary.json');
        const summaryObj = JSON.parse(summaryRaw);
        assertNoSecretFields(summaryObj, 'live summary.json');
        assert.equal(summaryObj.schema_version, 1, 'live summary.schema_version must be 1');
        assert.equal(summaryObj.status, 'completed', 'live summary.status must be completed');
        assert(MEDIA_POLICIES.includes(summaryObj.media_policy), 'live summary.media_policy invalid');
        assert.equal(summaryObj.dialogs.length, 1, 'live summary.dialogs length must be 1');

        const dlg = summaryObj.dialogs[0];
        assert(CHAT_TYPES.includes(dlg.chat_type), 'live dialog chat_type invalid');
        assert.equal(
          validateWindowsSafePath(`${dlg.rel_path}/manifest.json`, bundleRoot).valid,
          true,
          'live manifest path must be Windows-safe',
        );

        const dlgDir = path.join(bundleRoot, dlg.rel_path);
        const manifestRaw = fs.readFileSync(path.join(dlgDir, 'manifest.json'), 'utf8');
        const chatMd = fs.readFileSync(path.join(dlgDir, 'chat.md'), 'utf8');
        const jsonlRaw = fs.readFileSync(path.join(dlgDir, 'messages.jsonl'), 'utf8');
        const mediaDir = path.join(dlgDir, 'media');
        assert.equal(fs.existsSync(mediaDir) && fs.statSync(mediaDir).isDirectory(), true, 'live media/ dir required');

        assertNoKeyLeaksOnly(manifestRaw, 'live manifest.json');
        assertNoKeyLeaksOnly(chatMd, 'live chat.md');
        assertNoKeyLeaksOnly(jsonlRaw, 'live messages.jsonl');

        const manifestObj = JSON.parse(manifestRaw);
        assertNoSecretFields(manifestObj, 'live manifest.json');
        assert.equal(manifestObj.schema_version, 1, 'live manifest.schema_version must be 1');
        assert(CHAT_TYPES.includes(manifestObj.dialog?.chat_type), 'live manifest.dialog.chat_type invalid');

        assert(/^#\s+\S/m.test(chatMd), 'live chat.md must have level-1 heading');
        assert(/\d{4}-\d{2}-\d{2}[T\s]\d{2}:\d{2}/.test(chatMd), 'live chat.md must contain formatted timestamps');

        const jsonlLines = jsonlRaw
          .split(/\r?\n/)
          .map((l) => l.trim())
          .filter(Boolean);
        assert(jsonlLines.length >= 1, 'live messages.jsonl must have >= 1 line');
        for (let i = 0; i < jsonlLines.length; i += 1) {
          const row = JSON.parse(jsonlLines[i]);
          assertNoSecretFields(row, `live messages.jsonl[${i + 1}]`);
          assert(Number.isInteger(row.msg_id) && row.msg_id > 0, `live row ${i + 1}: msg_id > 0`);
          assert(Number.isInteger(row.timestamp) && row.timestamp >= 0, `live row ${i + 1}: timestamp >= 0`);
          assert.equal(typeof row.text, 'string', `live row ${i + 1}: text must be string`);
          assert(Array.isArray(row.attachments), `live row ${i + 1}: attachments must be array`);
        }

        for (const att of manifestObj.attachments || []) {
          if (att.rel_path) {
            assert.equal(
              validateWindowsSafePath(`${dlg.rel_path}/${att.rel_path}`, bundleRoot).valid,
              true,
              'live media attachment path must be Windows-safe',
            );
            assert.equal(
              fs.existsSync(path.join(dlgDir, att.rel_path)),
              true,
              'live downloaded media file must exist on disk',
            );
          }
        }

        t.diagnostic(
          `Live verification passed (accounts=${summaryReport.ac1_accounts_discovered}, dialogs=${summaryReport.ac3_synced_dialogs_count}, exported_msgs=${summaryReport.ac4_total_messages}, media=${summaryReport.ac4_media_files_count}, cancel_ms=${summaryReport.ac5_cancel_elapsed_ms}).`,
        );
      });
    } finally {
      if (fs.existsSync(ARTIFACTS_DIR)) {
        for (const name of fs.readdirSync(ARTIFACTS_DIR)) {
          if (name.includes('live')) {
            fs.rmSync(path.join(ARTIFACTS_DIR, name), { recursive: true, force: true });
          }
        }
        cleanupArtifactsIfEmpty();
      }
      if (!localAppExistedBefore && localAppDir && fs.existsSync(localAppDir)) {
        fs.rmSync(localAppDir, { recursive: true, force: true });
      }
    }

    assert.equal(fs.existsSync(ARTIFACTS_DIR), false, 'tests/.artifacts must be completely removed after live test');
    if (!localAppExistedBefore && localAppDir) {
      assert.equal(
        fs.existsSync(localAppDir),
        false,
        'LOCALAPPDATA/tg-archive must not remain after live test',
      );
    }
  });
}
