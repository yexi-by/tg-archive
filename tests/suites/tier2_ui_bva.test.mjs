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
    id: 'T2-F13-01',
    tier: 2,
    feature: 'F13',
    description: 'Minimum window 1024x680 with 5,000 dialogs and long CJK/emoji titles virtualizes with zero overflow',
  },
  {
    id: 'T2-F13-02',
    tier: 2,
    feature: 'F13',
    description: '1440x900 interactive light/dark theme toggle updates CSS tokens and preserves WCAG contrast',
  },
  {
    id: 'T2-F13-03',
    tier: 2,
    feature: 'F13',
    description: 'Empty client list onboarding state renders neutral Chinese guidance and scan action without errors',
  },
  {
    id: 'T2-F13-04',
    tier: 2,
    feature: 'F13',
    description: 'PasscodeModal shows invalid_passcode error banner on wrong passcode and unlocks on retry',
  },
  {
    id: 'T2-F13-05',
    tier: 2,
    feature: 'F13',
    description: 'HistoryView renders completed, failed, and cancelled run badges without horizontal overflow',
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

function assertM5UiReady() {
  for (const relPath of M5_UI_FILES) {
    const full = path.join(WORKSPACE_ROOT, relPath);
    if (!fs.existsSync(full)) {
      throw new Error(`Missing product file: ${relPath} (expected at ${full})`);
    }
  }
  const appSrc = fs.readFileSync(path.join(WORKSPACE_ROOT, 'src/App.tsx'), 'utf8');
  assert(!appSrc.includes('基础框架已就绪'), 'src/App.tsx still contains M1 placeholder');
}

async function withBuiltViteApp({ viewport = { width: 1440, height: 900 }, colorScheme = 'light', mockState = {} }, fn) {
  const build = runWorkspaceCommand('pnpm', ['build'], { cwd: WORKSPACE_ROOT });
  assert.equal(build.status, 0, `pnpm build failed:\n${build.stdout}\n${build.stderr}`);

  const viteEntry = path.join(WORKSPACE_ROOT, 'node_modules', 'vite', 'dist', 'node', 'index.js');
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
  test('T2-F13-01 [F13] Minimum window 1024x680 with 5,000 dialogs and long CJK/emoji titles virtualizes with zero overflow', async (t) => {
    assertM5UiReady();
    const dataset = generateSyntheticDialogs(5000);
    dataset.dialogs[0].title =
      '🚀 跨部门架构评审与文档归档超长测试群组名称_持续集成同步讨论_Alpha-Sentinel 🔥';
    dataset.dialogs[1].title =
      '📚 开源社区多语言技术文档协作与版本发布讨论频道_长标题边界测试_Beta-Sentinel ✨';

    await withBuiltViteApp(
      {
        viewport: { width: 1024, height: 680 },
        colorScheme: 'light',
        mockState: { clients: dataset.clients, dialogs: dataset.dialogs },
      },
      async (session) => {
        const result = await session.page.evaluate(() => {
          const bodyText = document.body.innerText || '';
          const hasPlaceholder = bodyText.includes('基础框架已就绪');

          const scrollContainerEls = Array.from(document.querySelectorAll('*')).filter((el) => {
            if (!(el instanceof HTMLElement)) return false;
            const style = getComputedStyle(el);
            return (
              (style.overflowY === 'auto' || style.overflowY === 'scroll') &&
              el.scrollHeight > 40000
            );
          });
          const scrollContainers = scrollContainerEls.map((el) => ({
            scrollHeight: el.scrollHeight,
            clientHeight: el.clientHeight,
            scrollWidth: el.scrollWidth,
            clientWidth: el.clientWidth,
          }));

          const rowNeedleRe = /#\d{4}|Alpha-Sentinel|Beta-Sentinel/;
          const rowScope = scrollContainerEls[0] || document.body;
          const dataIndexRows = Array.from(rowScope.querySelectorAll('[data-index]')).filter((el) => {
            if (!(el instanceof HTMLElement)) return false;
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0 && rowNeedleRe.test(el.textContent || '');
          });
          let renderedRows = dataIndexRows.length;
          if (renderedRows === 0) {
            const candidates = Array.from(
              rowScope.querySelectorAll('div, li, button, tr, [role="listitem"], [role="row"], [role="option"]'),
            ).filter((el) => {
              if (!(el instanceof HTMLElement)) return false;
              const r = el.getBoundingClientRect();
              const txt = el.textContent || '';
              return (
                r.width > 0 &&
                r.height >= 16 &&
                r.height <= 180 &&
                txt.length > 0 &&
                txt.length < 400 &&
                rowNeedleRe.test(txt)
              );
            });
            const candidateSet = new Set(candidates);
            renderedRows = candidates.filter((el) => {
              let p = el.parentElement;
              while (p && p !== rowScope) {
                if (candidateSet.has(p)) return false;
                p = p.parentElement;
              }
              return true;
            }).length;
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

          const clippedButtons = Array.from(document.querySelectorAll('button, input, select'))
            .filter((el) => {
              const r = el.getBoundingClientRect();
              if (r.width === 0 || r.height === 0) return false;
              if (r.left < -1 || r.right > window.innerWidth + 1) return true;
              if (isInVerticalScrollContainer(el)) return false;
              return r.top < -1 || r.bottom > window.innerHeight + 1;
            })
            .map((el) => el.textContent?.trim() || el.tagName);

          return {
            hasPlaceholder,
            docScrollWidth: document.documentElement.scrollWidth,
            docClientWidth: document.documentElement.clientWidth,
            scrollContainers,
            renderedRows,
            clippedButtons,
          };
        });

        assert(!result.hasPlaceholder, 'M1 placeholder must not appear');
        assert(
          result.docScrollWidth <= result.docClientWidth + 1,
          `1024x680 horizontal overflow: scrollWidth=${result.docScrollWidth}, clientWidth=${result.docClientWidth}`,
        );
        assert(
          result.scrollContainers.length >= 1,
          'Expected virtualized scroll container with scrollHeight > 40000 for 5,000 dialogs',
        );
        assert(
          result.renderedRows > 0 && result.renderedRows < 180,
          `Expected virtualized DOM row count (< 180), got ${result.renderedRows}`,
        );
        assert.deepEqual(
          result.clippedButtons,
          [],
          `Primary controls clipped outside 1024x680 viewport: ${JSON.stringify(result.clippedButtons)}`,
        );

        await t.test('max_file_size_mb enforces u32 integer IPC contract in UI and mock', async () => {
          await session.page.locator('[data-index="0"]').first().click();
          await session.page.locator('#export-output-dir').fill('D:\\synthetic\\exports\\bva_size');
          const sizeInput = session.page.locator('#max-file-size-input');
          await sizeInput.fill('12.5');
          assert.equal(await sizeInput.inputValue(), '12');

          await session.page.locator('button:has-text("开始导出")').click();
          await session.page.waitForFunction(() =>
            (window.__TAURI_MOCK_CALLS__ || []).some((c) => c.cmd === 'start_export_task'),
          );

          const exportCall = await session.page.evaluate(() =>
            (window.__TAURI_MOCK_CALLS__ || []).find((c) => c.cmd === 'start_export_task'),
          );
          assert(exportCall, 'Expected start_export_task call');
          assert.equal(exportCall.args.req.max_file_size_mb, 12);
          assert(Number.isInteger(exportCall.args.req.max_file_size_mb));

          const floatRejection = await session.page.evaluate(async () => {
            try {
              await window.__TAURI_INTERNALS__.invoke('start_export_task', {
                req: {
                  targets: [{ account_id: 'acc_1001', peer_id: 1000000 }],
                  start_ts: null,
                  end_ts: null,
                  incremental: false,
                  media_policy: 'documents_and_images',
                  max_file_size_mb: 12.5,
                  export_markdown: true,
                  export_jsonl: true,
                  output_dir: 'D:\\synthetic\\exports\\bva_size',
                  timezone_offset_minutes: 0,
                  force_close_running: false,
                },
              });
              return null;
            } catch (err) {
              return err;
            }
          });
          assert(floatRejection && floatRejection.code === 'serialization_error',
            `Expected serialization_error for float max_file_size_mb, got ${JSON.stringify(floatRejection)}`);
        });

        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T2-F13-02 [F13] 1440x900 interactive light/dark theme toggle updates CSS tokens and preserves WCAG contrast', async () => {
    assertM5UiReady();
    const dataset = generateSyntheticDialogs(30);

    await withBuiltViteApp(
      {
        viewport: { width: 1440, height: 900 },
        colorScheme: 'light',
        mockState: { clients: dataset.clients, dialogs: dataset.dialogs },
      },
      async (session) => {
        const readThemeMetrics = async () =>
          await session.page.evaluate(() => {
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
            const findVisibleEl = (needle) => {
              const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
              const list = [];
              let n;
              while ((n = walker.nextNode())) {
                if (!(n instanceof HTMLElement)) continue;
                const r = n.getBoundingClientRect();
                if (r.width > 0 && r.height > 0 && (n.innerText || '').includes(needle)) {
                  list.push({ el: n, area: r.width * r.height });
                }
              }
              list.sort((a, b) => a.area - b.area);
              return list[0]?.el || null;
            };

            const a1 = findVisibleEl('桌面客户端 Alpha');
            const a2 =
              findVisibleEl('项目讨论群 Alpha-Sentinel') ||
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
              findVisibleEl('图片与文档') ||
              findVisibleEl('媒体策略') ||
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
            let panes = [];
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
                    const pBg = resolveEffectiveBg(p);
                    const pFg = resolveEffectiveFg(p);
                    return {
                      bgColor: pBg ? `rgb(${Math.round(pBg[0])}, ${Math.round(pBg[1])}, ${Math.round(pBg[2])})` : null,
                      bgLum: pBg ? relLum(pBg) : null,
                      contrast: pBg && pFg ? contrastRatio(pBg, pFg) : null,
                    };
                  });
                }
              }
            }

            const rootStyle = getComputedStyle(document.documentElement);
            const contentProbe = document.querySelector('main, #root > *, #root') || document.body;
            const bg = resolveEffectiveBg(contentProbe);
            const fg = resolveEffectiveFg(contentProbe);
            return {
              dataTheme: document.documentElement.dataset.theme || null,
              bgToken: rootStyle.getPropertyValue('--bg-window').trim(),
              bgColor: bg ? `rgb(${Math.round(bg[0])}, ${Math.round(bg[1])}, ${Math.round(bg[2])})` : null,
              bgLum: bg ? relLum(bg) : null,
              contrast: bg && fg ? contrastRatio(bg, fg) : null,
              panes,
            };
          });

        const before = await readThemeMetrics();
        assert(before.bgLum !== null && before.bgLum > 0.65, `Initial light luminance expected > 0.65, got ${before.bgLum}`);
        assert(before.contrast >= 4.5, `Light contrast expected >= 4.5, got ${before.contrast}`);
        assert.equal(before.panes.length, 3, 'Expected 3 rendered panes in theme test');

        const darkSwitchBtn = session.page
          .locator(
            'button:has-text("深色"), [role="radio"]:has-text("深色"), [role="tab"]:has-text("深色"), button[aria-label*="深色"], button[title*="深色"]',
          )
          .first();
        const genericToggleBtn = session.page
          .locator(
            'button[aria-label*="主题"], button[title*="主题"], button:has-text("切换主题"), button:has-text("外观"), button:has-text("主题")',
          )
          .first();
        if ((await darkSwitchBtn.count()) > 0) {
          await darkSwitchBtn.click();
        } else {
          assert((await genericToggleBtn.count()) > 0, 'M5 UI must expose an interactive theme toggle or segmented control');
          await genericToggleBtn.click();
        }
        await session.page.waitForTimeout(120);

        const afterDark = await readThemeMetrics();
        assert.notEqual(
          afterDark.bgColor,
          before.bgColor,
          'Clicking dark theme control must change computed background color',
        );
        assert(afterDark.bgLum !== null && afterDark.bgLum < 0.25, `Toggled dark luminance expected < 0.25, got ${afterDark.bgLum}`);
        assert(afterDark.contrast >= 4.5, `Dark contrast expected >= 4.5, got ${afterDark.contrast}`);
        assert.equal(afterDark.panes.length, 3, 'Expected 3 rendered panes in dark mode');
        for (let i = 0; i < 3; i += 1) {
          assert.notEqual(afterDark.panes[i].bgColor, before.panes[i].bgColor, `Pane[${i}] background must change in dark mode`);
          assert(afterDark.panes[i].bgLum !== null && afterDark.panes[i].bgLum < 0.25, `Dark pane[${i}] luminance expected < 0.25, got ${afterDark.panes[i].bgLum}`);
          assert(afterDark.panes[i].contrast >= 4.5, `Dark pane[${i}] contrast expected >= 4.5, got ${afterDark.panes[i].contrast}`);
        }

        const lightSwitchBtn = session.page
          .locator(
            'button:has-text("浅色"), [role="radio"]:has-text("浅色"), [role="tab"]:has-text("浅色"), button[aria-label*="浅色"], button[title*="浅色"]',
          )
          .first();
        if ((await lightSwitchBtn.count()) > 0) {
          await lightSwitchBtn.click();
        } else {
          await genericToggleBtn.click();
        }
        await session.page.waitForTimeout(120);
        const restored = await readThemeMetrics();
        assert(restored.bgLum !== null && restored.bgLum > 0.65, 'Toggling back must restore light luminance');
        for (let i = 0; i < 3; i += 1) {
          assert(restored.panes[i].bgLum !== null && restored.panes[i].bgLum > 0.65, `Restored light pane[${i}] luminance expected > 0.65`);
        }
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T2-F13-03 [F13] Empty client list onboarding state renders neutral Chinese guidance and scan action without errors', async () => {
    assertM5UiReady();

    await withBuiltViteApp(
      {
        viewport: { width: 1280, height: 800 },
        colorScheme: 'light',
        mockState: { clients: [], dialogs: [] },
      },
      async (session) => {
        const state = await session.page.evaluate(() => {
          const text = document.body.innerText || '';
          const buttons = Array.from(document.querySelectorAll('button')).map((b) =>
            (b.innerText || '').trim(),
          );
          return {
            text,
            buttons,
            mockCalls: (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd),
            scrollWidth: document.documentElement.scrollWidth,
            clientWidth: document.documentElement.clientWidth,
          };
        });

        assert(!state.text.includes('基础框架已就绪'));
        assertR5Neutral(state.text, 'empty onboarding UI');
        assert(state.mockCalls.includes('scan_local_clients'), 'Must invoke scan_local_clients on mount');
        assert(
          /(未发现|未检测到|暂无|扫描|添加)/.test(state.text),
          `Expected neutral Chinese empty onboarding guidance, got: ${state.text.slice(0, 300)}`,
        );
        assert(
          state.buttons.some((b) => /(扫描|添加)/.test(b)),
          `Expected scan/add action button in onboarding UI, got buttons: ${JSON.stringify(state.buttons)}`,
        );
        assert(state.scrollWidth <= state.clientWidth + 1);
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T2-F13-04 [F13] PasscodeModal shows invalid_passcode error banner on wrong passcode and unlocks on retry', async () => {
    assertM5UiReady();
    const dataset = generateSyntheticDialogs(20);
    dataset.clients[1].passcode_locked = true;
    dataset.clients[1].passcode_unlocked = false;

    await withBuiltViteApp(
      {
        viewport: { width: 1440, height: 900 },
        colorScheme: 'light',
        mockState: {
          clients: dataset.clients,
          dialogs: dataset.dialogs,
          passcodes: { client_beta: 'secret-pass' },
        },
      },
      async (session) => {
        const unlockTrigger = session.page
          .locator('button:has-text("解锁"), button[title*="解锁"], button[aria-label*="解锁"]')
          .first();
        if ((await unlockTrigger.count()) > 0) {
          await unlockTrigger.click();
        } else {
          await session.page.getByText('桌面客户端 Beta').first().click();
        }

        const pwdInput = session.page.locator('input[type="password"]').first();
        await pwdInput.waitFor({ state: 'visible', timeout: 3000 });
        const beforeWrongText = await session.page.evaluate(
          () => (document.querySelector('[role="dialog"]')?.innerText || document.body.innerText || ''),
        );

        await pwdInput.fill('wrong-pass');
        const submitBtn = session.page
          .locator('[role="dialog"] button[type="submit"], [role="dialog"] button:has-text("解锁"), [role="dialog"] button:has-text("确认")')
          .first();
        if ((await submitBtn.count()) > 0) {
          await submitBtn.click();
        } else {
          await pwdInput.press('Enter');
        }
        await session.page.waitForTimeout(150);

        const afterWrong = await session.page.evaluate(() => ({
          modalText: (document.querySelector('[role="dialog"]')?.innerText || document.body.innerText || ''),
          alertTexts: Array.from(
            document.querySelectorAll('[role="alert"], [aria-live="assertive"], [data-error]'),
          ).map((el) => (el.textContent || '').trim()),
          pwdVisible: Boolean(document.querySelector('input[type="password"]')),
          calls: (window.__TAURI_MOCK_CALLS__ || []).filter((c) => c.cmd === 'unlock_client_passcode'),
        }));

        assert(afterWrong.calls.length >= 1, 'Expected unlock_client_passcode invocation');
        const errorRe = /(本地密码不正确|密码不正确|密码错误|解锁失败|invalid_passcode|不正确|错误|失败)/i;
        const hasNewBannerError =
          afterWrong.alertTexts.some((t) => errorRe.test(t)) ||
          (errorRe.test(afterWrong.modalText) && !errorRe.test(beforeWrongText));
        assert(
          hasNewBannerError,
          `Expected genuine passcode error banner after wrong passcode, got modalText=${JSON.stringify(afterWrong.modalText)} alerts=${JSON.stringify(afterWrong.alertTexts)}`,
        );
        assert(afterWrong.pwdVisible, 'PasscodeModal must remain open after wrong passcode for retry');

        await pwdInput.fill('secret-pass');
        if ((await submitBtn.count()) > 0) {
          await submitBtn.click();
        } else {
          await pwdInput.press('Enter');
        }
        await session.page.waitForTimeout(150);

        const pwdStillVisible = await session.page.locator('input[type="password"]').count();
        assert.equal(pwdStillVisible, 0, 'PasscodeModal must close after valid passcode unlock');
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });

  test('T2-F13-05 [F13] HistoryView renders completed, failed, and cancelled run badges without horizontal overflow', async () => {
    assertM5UiReady();
    const dataset = generateSyntheticDialogs(20);
    const history = [
      {
        run_id: 'run_completed_01',
        started_at: 1_764_547_000,
        finished_at: 1_764_547_035,
        output_dir: 'D:\\synthetic\\exports\\run_01',
        total_dialogs: 5,
        exported_dialogs: 5,
        failed_dialogs: 0,
        total_messages: 240,
        total_media: 18,
        status: 'completed',
        errors: [],
      },
      {
        run_id: 'run_cancelled_02',
        started_at: 1_764_547_100,
        finished_at: 1_764_547_108,
        output_dir: 'D:\\synthetic\\exports\\run_02',
        total_dialogs: 10,
        exported_dialogs: 3,
        failed_dialogs: 0,
        total_messages: 42,
        total_media: 3,
        status: 'cancelled',
        errors: [],
      },
      {
        run_id: 'run_failed_03',
        started_at: 1_764_547_200,
        finished_at: 1_764_547_212,
        output_dir: 'D:\\synthetic\\exports\\run_03',
        total_dialogs: 4,
        exported_dialogs: 2,
        failed_dialogs: 2,
        total_messages: 19,
        total_media: 1,
        status: 'failed',
        errors: ['network timeout on peer 1000001'],
      },
    ];

    await withBuiltViteApp(
      {
        viewport: { width: 1440, height: 900 },
        colorScheme: 'light',
        mockState: { clients: dataset.clients, dialogs: dataset.dialogs, exportHistory: history },
      },
      async (session) => {
        const historyBtn = session.page
          .locator('button:has-text("导出历史"), button:has-text("历史记录"), button:has-text("历史")')
          .first();
        assert((await historyBtn.count()) > 0, 'M5 UI must expose a HistoryView navigation control');
        await historyBtn.click();
        await session.page.waitForTimeout(150);

        const view = await session.page.evaluate(() => ({
          text: document.body.innerText || '',
          scrollWidth: document.documentElement.scrollWidth,
          clientWidth: document.documentElement.clientWidth,
          calls: (window.__TAURI_MOCK_CALLS__ || []).map((c) => c.cmd),
        }));

        assertR5Neutral(view.text, 'HistoryView rendered text');
        assert(
          view.calls.includes('get_export_history') || view.text.includes('run_01'),
          'HistoryView must hydrate via get_export_history or render export history entries',
        );
        assert(
          /(已完成|completed)/.test(view.text) &&
            /(已取消|cancelled)/.test(view.text) &&
            /(失败|failed)/.test(view.text),
          `HistoryView must render completed, cancelled, and failed status badges, got: ${view.text.slice(0, 400)}`,
        );
        assert(
          view.scrollWidth <= view.clientWidth + 1,
          `Horizontal overflow in HistoryView: ${view.scrollWidth} > ${view.clientWidth}`,
        );
        assert.deepEqual(session.consoleErrors, []);
        assert.deepEqual(session.pageErrors, []);
      },
    );
  });
}
