import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { launchBrowserSession } from './browser.mjs';
import { WORKSPACE_ROOT } from './fixtures.mjs';
import { runWorkspaceCommand } from './proc_proxy.mjs';
import { injectTauriMock } from './tauri_mock.mjs';

export const M5_UI_FILES = Object.freeze([
  'src/App.tsx',
  'src/lib/tauri.ts',
  'src/stores/appStore.ts',
  'src/components/Sidebar.tsx',
  'src/components/DialogListPane.tsx',
  'src/components/ExportInspector.tsx',
  'src/components/HistoryView.tsx',
  'src/components/ClientSettingsModal.tsx',
  'src/components/PasscodeModal.tsx',
]);

export function readWorkspaceFile(relPath) {
  const full = path.join(WORKSPACE_ROOT, relPath);
  if (!fs.existsSync(full)) {
    throw new Error(`Missing product file: ${relPath} (expected at ${full})`);
  }
  return fs.readFileSync(full, 'utf8');
}

export function assertM5UiReady() {
  for (const relPath of M5_UI_FILES) {
    readWorkspaceFile(relPath);
  }
  const appSrc = readWorkspaceFile('src/App.tsx');
  assert(
    !appSrc.includes('基础框架已就绪'),
    'src/App.tsx still contains M1 placeholder "基础框架已就绪"',
  );
}

/**
 * Builds the frontend bundle, serves it on an ephemeral localhost Vite preview port,
 * launches a headless browser session with strict Tauri IPC mocks injected, and
 * tears everything down cleanly in `finally`.
 */
export async function withBuiltViteApp(
  { viewport = { width: 1440, height: 900 }, colorScheme = 'light', mockState = {} },
  fn,
) {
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
