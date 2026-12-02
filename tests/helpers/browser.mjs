import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { TESTS_DIR } from './fixtures.mjs';

function existingFile(candidates) {
  for (const candidate of candidates) {
    if (candidate && fs.existsSync(candidate)) {
      return candidate;
    }
  }
  return null;
}

function queryNpmGlobalRoot() {
  try {
    const out =
      process.platform === 'win32'
        ? execFileSync('cmd.exe', ['/d', '/c', 'npm', 'root', '-g'], {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'ignore'],
            windowsHide: true,
          }).trim()
        : execFileSync('npm', ['root', '-g'], {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'ignore'],
          }).trim();
    return out || null;
  } catch {
    return null;
  }
}

export async function resolvePlaywrightCore() {
  const explicit = process.env.PLAYWRIGHT_CORE_PATH;
  if (explicit) {
    const entry = fs.existsSync(explicit) && fs.statSync(explicit).isDirectory()
      ? path.join(explicit, 'index.mjs')
      : explicit;
    if (fs.existsSync(entry)) {
      return await import(pathToFileURL(entry).href);
    }
  }

  const localEntry = path.join(TESTS_DIR, 'node_modules', 'playwright-core', 'index.mjs');
  if (fs.existsSync(localEntry)) {
    return await import(pathToFileURL(localEntry).href);
  }

  try {
    return await import('playwright-core');
  } catch {
    // Continue searching dynamic host global paths
  }

  const nodeModulesRoots = [
    path.join(path.dirname(process.execPath), 'node_modules'),
    path.join(path.dirname(path.dirname(process.execPath)), 'node_modules'),
  ];

  const npmGlobalRoot = queryNpmGlobalRoot();
  if (npmGlobalRoot) {
    nodeModulesRoots.push(npmGlobalRoot);
  }
  if (process.env.APPDATA) {
    nodeModulesRoots.push(path.join(process.env.APPDATA, 'npm', 'node_modules'));
  }
  if (process.env.PNPM_HOME) {
    nodeModulesRoots.push(path.join(process.env.PNPM_HOME, 'global', '5', 'node_modules'));
  }

  const candidatePaths = [];
  for (const root of nodeModulesRoots) {
    candidatePaths.push(
      path.join(root, '@playwright', 'mcp', 'node_modules', 'playwright-core', 'index.mjs'),
      path.join(root, 'playwright-core', 'index.mjs'),
    );
  }

  const resolved = existingFile(candidatePaths);
  if (!resolved) {
    throw new Error(
      `Unable to locate playwright-core dynamically. Checked local node_modules, process.execPath node_modules, and npm root -g.`,
    );
  }

  return await import(pathToFileURL(resolved).href);
}

export function findBrowserExecutable() {
  const envOverride =
    process.env.TG_ARCHIVE_TEST_BROWSER || process.env.TG_ARCHIVE_BROWSER_PATH || '';
  if (envOverride && fs.existsSync(envOverride)) {
    return envOverride;
  }

  const programFilesX86 = process.env['ProgramFiles(x86)'] || process.env.PROGRAMFILESX86 || '';
  const programFiles = process.env.ProgramFiles || process.env.PROGRAMFILES || '';
  const localAppData = process.env.LOCALAPPDATA || '';

  const candidates = [
    programFilesX86 && path.join(programFilesX86, 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
    programFiles && path.join(programFiles, 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
    programFiles && path.join(programFiles, 'Google', 'Chrome', 'Application', 'chrome.exe'),
    programFilesX86 && path.join(programFilesX86, 'Google', 'Chrome', 'Application', 'chrome.exe'),
    localAppData && path.join(localAppData, 'Google', 'Chrome', 'Application', 'chrome.exe'),
  ];

  const found = existingFile(candidates);
  if (!found) {
    throw new Error('No Chromium-based browser executable (msedge.exe / chrome.exe) found');
  }
  return found;
}

export async function launchBrowserSession({
  viewport = { width: 1440, height: 900 },
  colorScheme = 'light',
} = {}) {
  const pw = await resolvePlaywrightCore();
  const executablePath = findBrowserExecutable();

  const browser = await pw.chromium.launch({
    executablePath,
    headless: true,
    args: ['--disable-gpu', '--no-sandbox'],
  });

  const consoleErrors = [];
  const pageErrors = [];
  let context = null;

  try {
    context = await browser.newContext({
      viewport,
      colorScheme,
    });
    const page = await context.newPage();
    page.on('console', (msg) => {
      if (msg.type() === 'error') {
        consoleErrors.push(msg.text());
      }
    });
    page.on('pageerror', (err) => {
      pageErrors.push(err?.message || String(err));
    });

    let closed = false;
    const close = async () => {
      if (closed) {
        return;
      }
      closed = true;
      try {
        await context.close();
      } catch {
        // Ignore close errors
      }
      try {
        await browser.close();
      } catch {
        // Ignore close errors
      }
    };

    return {
      browser,
      context,
      page,
      executablePath,
      consoleErrors,
      pageErrors,
      close,
    };
  } catch (err) {
    if (context) {
      await context.close().catch(() => {});
    }
    await browser.close().catch(() => {});
    throw err;
  }
}
