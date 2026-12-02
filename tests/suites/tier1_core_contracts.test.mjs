import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import {
  CHAT_TYPES,
  TESTS_DIR,
  WORKSPACE_ROOT,
  assertR5Neutral,
  createSyntheticAppDb,
  generateSyntheticDialogs,
  querySyntheticAppDb,
  withTempDir,
} from '../helpers/fixtures.mjs';
import {
  connectViaHttpConnect,
  connectViaSocks5,
  isPidAlive,
  runCargoTestFilter,
  runRustHarnessTest,
  runWorkspaceCommand,
  spawnDummyProcess,
  startEchoServer,
  startHttpConnectProxy,
  startSocks5Proxy,
} from '../helpers/proc_proxy.mjs';
import {
  validateAccountSlot,
  validateClientWithAccounts,
  validateDialogItem,
  validateProxyConfig,
} from '../helpers/schema_validator.mjs';

export const SUITE_CASES = Object.freeze([
  // F1: Toolchain & Scaffolding
  { id: 'T1-F1-01', tier: 1, feature: 'F1', description: 'mise.toml declares node=26 & pnpm=12; package.json has React 19, TS, Tailwind v4, virtualizer, Zustand, Tauri v2' },
  { id: 'T1-F1-02', tier: 1, feature: 'F1', description: 'src-tauri/Cargo.toml uses edition=2024, pinned grammers/hermes-tdata/rusqlite/sysinfo/windows/tauri, zero tdl' },
  { id: 'T1-F1-03', tier: 1, feature: 'F1', description: 'cargo test and cargo clippy --all-targets -- -D warnings pass in src-tauri' },
  { id: 'T1-F1-04', tier: 1, feature: 'F1', description: 'pnpm tsc --noEmit and pnpm build pass and emit dist/index.html' },
  { id: 'T1-F1-05', tier: 1, feature: 'F1', description: 'tauri.conf.json enforces minWidth>=1024, minHeight>=680; capabilities/default.json valid; cargo check passes' },

  // F2: tdata to grammers-session 0.12 Bridge
  { id: 'T1-F2-01', tier: 1, feature: 'F2', description: 'tdata_bridge.rs uses api_id = 2040 and TDesktop::with_options, bypassing TDesktop::from_default' },
  { id: 'T1-F2-02', tier: 1, feature: 'F2', description: 'Cargo.toml uses grammers-session default-features=false; tdata_bridge builds MemorySession & SessionData' },
  { id: 'T1-F2-03', tier: 1, feature: 'F2', description: 'tdata_bridge maps (index, dc_id, user_id, auth_key_bytes) without persisting plaintext auth keys' },
  { id: 'T1-F2-04', tier: 1, feature: 'F2', description: 'cargo test tdata_bridge executes >=1 passing test for multi-slot account enumeration' },
  { id: 'T1-F2-05', tier: 1, feature: 'F2', description: 'models.rs ClientWithAccounts & AccountSlot match IPC schema without key fields' },

  // F3: In-Memory Local Passcode Unlock
  { id: 'T1-F3-01', tier: 1, feature: 'F3', description: 'error.rs & tdata_bridge.rs map ChecksumMismatch/DecryptionFailed to PasscodeRequired/InvalidPasscode' },
  { id: 'T1-F3-02', tier: 1, feature: 'F3', description: 'commands.rs exposes unlock_client_passcode & lock_client_passcode IPC commands' },
  { id: 'T1-F3-03', tier: 1, feature: 'F3', description: 'Cargo.toml uses zeroize; passcode/key buffers zeroized in memory without disk persistence' },
  { id: 'T1-F3-04', tier: 1, feature: 'F3', description: 'cargo test passcode executes >=1 passing test covering unlock/lock flow' },
  { id: 'T1-F3-05', tier: 1, feature: 'F3', description: 'PasscodeModal.tsx invokes unlock_client_passcode with R5-compliant neutral copy' },

  // F4: Multi-Source Client Discovery
  { id: 'T1-F4-01', tier: 1, feature: 'F4', description: 'discovery/scanner.rs uses sysinfo to enumerate running processes and extract -workdir args' },
  { id: 'T1-F4-02', tier: 1, feature: 'F4', description: 'discovery/scanner.rs covers %APPDATA%\\Telegram Desktop\\tdata, portable tdata\\key_datas, and scan roots' },
  { id: 'T1-F4-03', tier: 1, feature: 'F4', description: 'discovery/lnk.rs resolves .lnk shortcut target & launch arguments' },
  { id: 'T1-F4-04', tier: 1, feature: 'F4', description: 'discovery deduplicates by canonicalized tdata_path while preserving exe_path & launch_args' },
  { id: 'T1-F4-05', tier: 1, feature: 'F4', description: 'cargo test discovery passes >=1 test; commands.rs exposes scan_local_clients & add_scan_root' },

  // F5: Per-Client Mutex & RAII Process Guard
  { id: 'T1-F5-01', tier: 1, feature: 'F5', description: 'discovery/process_guard.rs serializes access via per-tdata_path tokio::sync::Mutex' },
  { id: 'T1-F5-02', tier: 1, feature: 'F5', description: 'Process guard targets only matching client PIDs without disrupting unrelated processes' },
  { id: 'T1-F5-03', tier: 1, feature: 'F5', description: 'Process guard issues WM_CLOSE, waits for process exit, and performs TCP drain wait' },
  { id: 'T1-F5-04', tier: 1, feature: 'F5', description: 'RAII ClientSessionLease relaunches client with original exe_path & launch_args on Drop' },
  { id: 'T1-F5-05', tier: 1, feature: 'F5', description: 'cargo test process_guard executes >=1 passing test' },

  // F6: Windows System Proxy & SOCKS5 / HTTP CONNECT
  { id: 'T1-F6-01', tier: 1, feature: 'F6', description: 'models.rs defines ProxyMode & ProxyConfig; commands.rs exposes update_client_settings' },
  { id: 'T1-F6-02', tier: 1, feature: 'F6', description: 'telegram/proxy.rs reads WinINet registry (ProxyEnable/ProxyServer/ProxyOverride/AutoConfigURL) + WinHTTP/env fallback' },
  { id: 'T1-F6-03', tier: 1, feature: 'F6', description: 'telegram/proxy.rs supports Direct/TUN and native socks5:// proxy transport' },
  { id: 'T1-F6-04', tier: 1, feature: 'F6', description: 'telegram/proxy.rs implements authenticated loopback SOCKS5-to-HTTP-CONNECT relay' },
  { id: 'T1-F6-05', tier: 1, feature: 'F6', description: 'cargo test proxy executes >=1 passing test' },

  // F7: Live Sync, Chat Folders & Three-Stage Pruning
  { id: 'T1-F7-01', tier: 1, feature: 'F7', description: 'telegram/active_filter.rs uses get_me() and GetDialogFilters (TextWithEntities + peer/flag rules)' },
  { id: 'T1-F7-02', tier: 1, feature: 'F7', description: 'models.rs & active_filter.rs cover all 5 ChatType variants' },
  { id: 'T1-F7-03', tier: 1, feature: 'F7', description: 'active_filter.rs implements three-stage pruning with GetHistory(offset_date = end_ts + 1, limit = 1)' },
  { id: 'T1-F7-04', tier: 1, feature: 'F7', description: 'commands.rs exposes sync_active_dialogs streaming SyncProgressEvent via Channel' },
  { id: 'T1-F7-05', tier: 1, feature: 'F7', description: 'cargo test active_filter executes >=1 passing test' },

  // F8: Offline SQLite Cache & <100ms 5k Filtering
  { id: 'T1-F8-01', tier: 1, feature: 'F8', description: 'db/store.rs targets %LOCALAPPDATA%\\tg-archive\\app.db (rusqlite bundled) with indexed schema' },
  { id: 'T1-F8-02', tier: 1, feature: 'F8', description: 'db/store.rs & cargo test db:: verify client/account/dialog/watermark/run upsert & readback' },
  { id: 'T1-F8-03', tier: 1, feature: 'F8', description: '5,000-dialog keyword query completes in < 100 ms in Rust store and SQLite harness' },
  { id: 'T1-F8-04', tier: 1, feature: 'F8', description: '5,000-dialog folder + chat_types query completes in < 100 ms' },
  { id: 'T1-F8-05', tier: 1, feature: 'F8', description: '5,000-dialog date-range query completes in < 100 ms and query_cached_dialogs contract aligns' },
]);

function readProductFile(relPath) {
  const full = path.join(WORKSPACE_ROOT, relPath);
  if (!fs.existsSync(full)) {
    throw new Error(`Missing product file: ${relPath} (expected at ${full})`);
  }
  return fs.readFileSync(full, 'utf8');
}

function srcTauriDir() {
  const dir = path.join(WORKSPACE_ROOT, 'src-tauri');
  if (!fs.existsSync(path.join(dir, 'Cargo.toml'))) {
    throw new Error(`Missing src-tauri/Cargo.toml at ${dir}`);
  }
  return dir;
}

if (process.env.TG_ARCHIVE_E2E_LIST_ONLY !== '1') {
  // ---------------- F1: Toolchain & Scaffolding ----------------
  test('T1-F1-01 [F1] mise.toml & package.json toolchain and frontend dependencies', () => {
    const mise = readProductFile('mise.toml');
    assert.match(mise, /node\s*=\s*"26"/);
    assert.match(mise, /pnpm\s*=\s*"12"/);

    const pkg = JSON.parse(readProductFile('package.json'));
    const allDeps = { ...(pkg.dependencies || {}), ...(pkg.devDependencies || {}) };
    assert.match(allDeps.react || '', /\^?19\./);
    assert(allDeps.typescript, 'typescript dependency required');
    assert.match(allDeps.tailwindcss || '', /\^?4\./);
    assert(allDeps['@tanstack/react-virtual'], '@tanstack/react-virtual required');
    assert(allDeps.zustand, 'zustand required');
    assert.match(allDeps['@tauri-apps/api'] || '', /\^?2\.13/);
  });

  test('T1-F1-02 [F1] Cargo.toml Edition 2024 & pinned pure-Rust dependencies (no tdl)', () => {
    const cargo = readProductFile('src-tauri/Cargo.toml');
    assert.match(cargo, /edition\s*=\s*"2024"/);
    assert.match(cargo, /grammers-client\s*=.*0\.12/);
    assert.match(cargo, /grammers-mtsender\s*=.*0\.12/);
    assert.match(cargo, /grammers-session\s*=.*0\.12/);
    assert.match(cargo, /grammers-tl-types\s*=.*0\.12/);
    assert.match(cargo, /hermes-tdata\s*=.*0\.2/);
    assert.match(cargo, /rusqlite\s*=.*0\.43.*bundled|rusqlite\s*=.*bundled.*0\.43/s);
    assert.match(cargo, /sysinfo\s*=.*0\.40/);
    assert.match(cargo, /windows\s*=.*0\.62/);
    assert.match(cargo, /tauri\s*=.*2\.13/);
    assert.doesNotMatch(cargo, /\btdl\b/i);
  });

  test('T1-F1-03 [F1] cargo test and cargo clippy --all-targets -- -D warnings pass', () => {
    const tauriDir = srcTauriDir();
    const testRes = runCargoTestFilter(tauriDir, null);
    assert(testRes.totalPassed > 0, 'cargo test must pass > 0 tests');

    const clippy = runWorkspaceCommand(
      'cargo',
      ['clippy', '--all-targets', '--', '-D', 'warnings'],
      { cwd: tauriDir },
    );
    assert.equal(
      clippy.status,
      0,
      `cargo clippy failed:\n${clippy.stdout}\n${clippy.stderr}`,
    );
  });

  test('T1-F1-04 [F1] pnpm tsc --noEmit and pnpm build pass and emit dist/index.html', () => {
    assert(fs.existsSync(path.join(WORKSPACE_ROOT, 'package.json')), 'Missing package.json');
    const tsc = runWorkspaceCommand('pnpm', ['exec', 'tsc', '--noEmit'], { cwd: WORKSPACE_ROOT });
    assert.equal(tsc.status, 0, `tsc failed:\n${tsc.stdout}\n${tsc.stderr}`);

    const build = runWorkspaceCommand('pnpm', ['build'], { cwd: WORKSPACE_ROOT });
    assert.equal(build.status, 0, `pnpm build failed:\n${build.stdout}\n${build.stderr}`);
    assert(
      fs.existsSync(path.join(WORKSPACE_ROOT, 'dist', 'index.html')),
      'pnpm build must emit dist/index.html',
    );
  });

  test('T1-F1-05 [F1] tauri.conf.json window constraints, capabilities, and cargo check', () => {
    const conf = JSON.parse(readProductFile('src-tauri/tauri.conf.json'));
    const win = conf?.app?.windows?.[0];
    assert(win, 'tauri.conf.json must define app.windows[0]');
    assert(win.minWidth >= 1024, `minWidth must be >= 1024, got ${win.minWidth}`);
    assert(win.minHeight >= 680, `minHeight must be >= 680, got ${win.minHeight}`);

    const cap = JSON.parse(readProductFile('src-tauri/capabilities/default.json'));
    assert(Array.isArray(cap.permissions) && cap.permissions.includes('core:default'));

    const check = runWorkspaceCommand('cargo', ['check', '--all-targets'], { cwd: srcTauriDir() });
    assert.equal(check.status, 0, `cargo check failed:\n${check.stderr}`);
  });

  // ---------------- F2: tdata to grammers-session 0.12 Bridge ----------------
  test('T1-F2-01 [F2] tdata_bridge.rs uses api_id = 2040 and TDesktop::with_options (never from_default)', () => {
    const bridge = readProductFile('src-tauri/src/telegram/tdata_bridge.rs');
    assert.match(bridge, /2040/);
    assert.match(bridge, /TDesktop::with_options/);
    assert.doesNotMatch(bridge, /TDesktop::from_default\s*\(/);
  });

  test('T1-F2-02 [F2] grammers-session default-features=false & MemorySession/SessionData mapping', () => {
    const cargo = readProductFile('src-tauri/Cargo.toml');
    assert.match(cargo, /grammers-session\s*=\s*\{[^}]*default-features\s*=\s*false/);
    const bridge = readProductFile('src-tauri/src/telegram/tdata_bridge.rs');
    assert.match(bridge, /MemorySession/);
    assert.match(bridge, /SessionData/);
  });

  test('T1-F2-03 [F2] tdata_bridge maps (index, dc_id, user_id, auth_key_bytes) without persisting keys', () => {
    const bridge = readProductFile('src-tauri/src/telegram/tdata_bridge.rs');
    assert.match(bridge, /dc_id/);
    assert.match(bridge, /user_id/);
    assert.match(bridge, /auth_key/);
    const store = readProductFile('src-tauri/src/db/store.rs');
    assert.doesNotMatch(store, /auth_key_bytes\s+TEXT|auth_key_bytes\s+BLOB/i);
  });

  test('T1-F2-04 [F2] cargo test tdata_bridge executes >=1 passing test', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'tdata_bridge');
    assert(res.totalPassed >= 1);
  });

  test('T1-F2-05 [F2] models.rs ClientWithAccounts & AccountSlot match IPC schema without key fields', () => {
    const models = readProductFile('src-tauri/src/models.rs');
    assert.match(models, /pub struct AccountSlot/);
    assert.match(models, /pub struct ClientWithAccounts/);
    assert.match(models, /pub slot_index:\s*i32/);
    assert.match(models, /pub dc_id:\s*i32/);
    assert.doesNotMatch(models, /auth_key|passcode:\s*String|passcode:\s*Option/);

    const rustModels = runRustHarnessTest(TESTS_DIR, 'e2e_f2_models_ipc_serialization_contract');
    assert.equal(rustModels.totalPassed, 1);

    const dataset = generateSyntheticDialogs(3);
    validateClientWithAccounts(dataset.clients[0]);
    validateAccountSlot(dataset.accounts[0]);
  });

  // ---------------- F3: In-Memory Local Passcode Unlock ----------------
  test('T1-F3-01 [F3] error.rs & tdata_bridge.rs define PasscodeRequired & InvalidPasscode', () => {
    const err = readProductFile('src-tauri/src/error.rs');
    assert.match(err, /PasscodeRequired/);
    assert.match(err, /InvalidPasscode/);
    const bridge = readProductFile('src-tauri/src/telegram/tdata_bridge.rs');
    assert.match(bridge, /ChecksumMismatch|DecryptionFailed/);
    assert.match(bridge, /PasscodeRequired/);
    assert.match(bridge, /InvalidPasscode/);
  });

  test('T1-F3-02 [F3] commands.rs exposes unlock_client_passcode & lock_client_passcode', () => {
    const commands = readProductFile('src-tauri/src/commands.rs');
    assert.match(commands, /pub async fn unlock_client_passcode/);
    assert.match(commands, /pub async fn lock_client_passcode/);
  });

  test('T1-F3-03 [F3] Cargo.toml includes zeroize & tdata_bridge/state zeroize passcode/key buffers', () => {
    const cargo = readProductFile('src-tauri/Cargo.toml');
    assert.match(cargo, /\bzeroize\b/);
    const bridge = readProductFile('src-tauri/src/telegram/tdata_bridge.rs');
    assert.match(bridge, /zeroize|Zeroize|Zeroizing/);
  });

  test('T1-F3-04 [F3] cargo test passcode executes >=1 passing test', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'passcode');
    assert(res.totalPassed >= 1);
  });

  test('T1-F3-05 [F3] PasscodeModal.tsx invokes unlock_client_passcode with neutral copy', () => {
    const modal = readProductFile('src/components/PasscodeModal.tsx');
    assert.match(modal, /unlock_client_passcode/);
    assertR5Neutral(modal, 'PasscodeModal.tsx');
  });

  // ---------------- F4: Multi-Source Client Discovery ----------------
  test('T1-F4-01 [F4] discovery/scanner.rs enumerates running processes with sysinfo & -workdir', () => {
    const scanner = readProductFile('src-tauri/src/discovery/scanner.rs');
    assert.match(scanner, /sysinfo/);
    assert.match(scanner, /-workdir/);
  });

  test('T1-F4-02 [F4] discovery/scanner.rs covers APPDATA default, portable key_datas, and scan roots', () => {
    const scanner = readProductFile('src-tauri/src/discovery/scanner.rs');
    assert.match(scanner, /APPDATA/);
    assert.match(scanner, /Telegram Desktop/);
    assert.match(scanner, /key_datas/);
  });

  test('T1-F4-03 [F4] discovery/lnk.rs resolves .lnk shortcut target & arguments', () => {
    const lnk = readProductFile('src-tauri/src/discovery/lnk.rs');
    assert.match(lnk, /lnk|ShellLink/);
    assert.match(lnk, /arguments|working_dir|target/i);
  });

  test('T1-F4-04 [F4] discovery deduplicates by canonicalized tdata_path preserving exe_path & launch_args', () => {
    const scanner = readProductFile('src-tauri/src/discovery/scanner.rs');
    assert.match(scanner, /canonicalize/);
    assert.match(scanner, /exe_path/);
    assert.match(scanner, /launch_args/);
  });

  test('T1-F4-05 [F4] cargo test discovery passes >=1 test & commands.rs exposes scan_local_clients/add_scan_root', () => {
    const commands = readProductFile('src-tauri/src/commands.rs');
    assert.match(commands, /pub async fn scan_local_clients/);
    assert.match(commands, /pub async fn add_scan_root/);
    const res = runCargoTestFilter(srcTauriDir(), 'discovery');
    assert(res.totalPassed >= 1);
  });

  // ---------------- F5: Per-Client Mutex & RAII Process Guard ----------------
  test('T1-F5-01 [F5] discovery/process_guard.rs implements per-tdata_path tokio::sync::Mutex', () => {
    const guard = readProductFile('src-tauri/src/discovery/process_guard.rs');
    assert.match(guard, /tokio::sync::Mutex/);
    assert.match(guard, /tdata_path/);
  });

  test('T1-F5-02 [F5] process_guard isolates matching client PIDs without disrupting unrelated processes', async () => {
    const guard = readProductFile('src-tauri/src/discovery/process_guard.rs');
    assert.match(guard, /resolve_process_candidate|matching_pids/);

    const rustGuard = runRustHarnessTest(
      TESTS_DIR,
      'e2e_f5_process_guard_pid_isolation_and_raii_relaunch',
    );
    assert.equal(rustGuard.totalPassed, 1);

    const target = await spawnDummyProcess({ args: ['-workdir', 'client_a'] });
    const other = await spawnDummyProcess({ args: ['-workdir', 'client_b'] });
    try {
      const res = await target.requestGracefulExit(2000);
      assert.equal(res.exited, true);
      assert.equal(isPidAlive(target.pid), false);
      assert.equal(isPidAlive(other.pid), true);
    } finally {
      await target.forceKill();
      await other.forceKill();
    }
  });

  test('T1-F5-03 [F5] process_guard uses WM_CLOSE + process exit wait + TCP drain delay', () => {
    const guard = readProductFile('src-tauri/src/discovery/process_guard.rs');
    assert.match(guard, /WM_CLOSE/);
    assert.match(guard, /drain|2000|from_secs\(2\)/i);

    const win32Res = runCargoTestFilter(
      srcTauriDir(),
      'win32_window_closer_handles_wm_close_tray_fallback_and_hang',
    );
    assert.equal(win32Res.totalPassed, 1);
  });

  test('T1-F5-04 [F5] RAII ClientSessionLease relaunches client with original exe_path & launch_args on Drop', () => {
    const guard = readProductFile('src-tauri/src/discovery/process_guard.rs');
    assert.match(guard, /ClientSessionLease/);
    assert.match(guard, /impl\s+Drop\s+for\s+ClientSessionLease/);
    assert.match(guard, /launch_args/);
  });

  test('T1-F5-05 [F5] cargo test process_guard executes >=1 passing test', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'process_guard');
    assert(res.totalPassed >= 1);
  });

  // ---------------- F6: Windows System Proxy & SOCKS5 / HTTP CONNECT ----------------
  test('T1-F6-01 [F6] models.rs defines ProxyMode/ProxyConfig & commands.rs exposes update_client_settings', () => {
    const models = readProductFile('src-tauri/src/models.rs');
    assert.match(models, /pub enum ProxyMode/);
    assert.match(models, /pub struct ProxyConfig/);
    validateProxyConfig({ mode: 'system', custom_url: null });
    validateProxyConfig({ mode: 'custom', custom_url: 'socks5://127.0.0.1:1080' });

    const commands = readProductFile('src-tauri/src/commands.rs');
    assert.match(commands, /pub async fn update_client_settings/);
  });

  test('T1-F6-02 [F6] telegram/proxy.rs reads WinINet registry + WinHTTP/env fallback', () => {
    const proxy = readProductFile('src-tauri/src/telegram/proxy.rs');
    assert.match(proxy, /Internet Settings/);
    assert.match(proxy, /ProxyEnable/);
    assert.match(proxy, /ProxyServer/);
    assert.match(proxy, /ProxyOverride/);
    assert.match(proxy, /WinHttp|HTTP_PROXY|HTTPS_PROXY|ALL_PROXY/i);
  });

  test('T1-F6-03 [F6] telegram/proxy.rs supports Direct/TUN and native socks5:// transport', async () => {
    const proxy = readProductFile('src-tauri/src/telegram/proxy.rs');
    assert.match(proxy, /socks5:\/\//);
    assert.match(proxy, /Direct/);

    const rustProxy = runRustHarnessTest(TESTS_DIR, 'e2e_f6_proxy_direct_and_socks5_resolution');
    assert.equal(rustProxy.totalPassed, 1);

    const echo = await startEchoServer();
    const socks = await startSocks5Proxy();
    try {
      const tun = await connectViaSocks5({
        proxyPort: socks.port,
        targetHost: '127.0.0.1',
        targetPort: echo.port,
      });
      const echoed = await new Promise((resolve, reject) => {
        tun.socket.once('error', reject);
        tun.socket.once('data', (d) => resolve(d.toString('utf8')));
        tun.socket.write('tier1-socks5');
      });
      tun.socket.destroy();
      assert.equal(echoed, 'tier1-socks5');
    } finally {
      await socks.close();
      await echo.close();
    }
  });

  test('T1-F6-04 [F6] telegram/proxy.rs implements authenticated loopback SOCKS5-to-HTTP-CONNECT relay', async () => {
    const proxy = readProductFile('src-tauri/src/telegram/proxy.rs');
    assert.match(proxy, /CONNECT/);
    assert.match(proxy, /127\.0\.0\.1/);

    const rustRelay = runRustHarnessTest(
      TESTS_DIR,
      'e2e_f6_loopback_socks5_to_http_connect_relay_roundtrip',
    );
    assert.equal(rustRelay.totalPassed, 1);

    const echo = await startEchoServer();
    const httpProxy = await startHttpConnectProxy();
    try {
      const tun = await connectViaHttpConnect({
        proxyPort: httpProxy.port,
        targetHost: '127.0.0.1',
        targetPort: echo.port,
      });
      const echoed = await new Promise((resolve, reject) => {
        tun.socket.once('error', reject);
        tun.socket.once('data', (d) => resolve(d.toString('utf8')));
        tun.socket.write('tier1-connect');
      });
      tun.socket.destroy();
      assert.equal(echoed, 'tier1-connect');
      assert.equal(httpProxy.stats.requests.length, 1);
    } finally {
      await httpProxy.close();
      await echo.close();
    }
  });

  test('T1-F6-05 [F6] cargo test proxy executes >=1 passing test', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'proxy');
    assert(res.totalPassed >= 1);
  });

  // ---------------- F7: Live Sync, Chat Folders & Three-Stage Pruning ----------------
  test('T1-F7-01 [F7] telegram/active_filter.rs uses get_me() and GetDialogFilters (TextWithEntities)', () => {
    const af = readProductFile('src-tauri/src/telegram/active_filter.rs');
    assert.match(af, /get_me/);
    assert.match(af, /GetDialogFilters/);
    assert.match(af, /TextWithEntities/);

    const rustAf = runRustHarnessTest(TESTS_DIR, 'e2e_f7_active_filter_pruning_and_folder_rules');
    assert.equal(rustAf.totalPassed, 1);
  });

  test('T1-F7-02 [F7] models.rs & active_filter.rs cover all 5 ChatType variants', () => {
    const models = readProductFile('src-tauri/src/models.rs');
    for (const variant of ['PrivateGroup', 'Supergroup', 'BasicGroup', 'Channel', 'DirectMessage']) {
      assert.match(models, new RegExp(`\\b${variant}\\b`));
    }
    const af = readProductFile('src-tauri/src/telegram/active_filter.rs');
    assert.match(af, /PrivateGroup/);
    assert.match(af, /DirectMessage/);

    const dataset = generateSyntheticDialogs(5);
    const seen = new Set(dataset.dialogs.map((d) => d.chat_type));
    for (const ct of CHAT_TYPES) {
      assert(seen.has(ct));
      validateDialogItem(dataset.dialogs.find((d) => d.chat_type === ct));
    }
  });

  test('T1-F7-03 [F7] active_filter.rs implements three-stage pruning + GetHistory boundary probe', () => {
    const af = readProductFile('src-tauri/src/telegram/active_filter.rs');
    assert.match(af, /GetHistory/);
    assert.match(af, /offset_date/);
    assert.match(af, /limit\s*:\s*1/);

    const rustAf = runRustHarnessTest(TESTS_DIR, 'e2e_f7_active_filter_pruning_and_folder_rules');
    assert.equal(rustAf.totalPassed, 1);
  });

  test('T1-F7-04 [F7] commands.rs exposes sync_active_dialogs streaming SyncProgressEvent via Channel', () => {
    const commands = readProductFile('src-tauri/src/commands.rs');
    assert.match(commands, /pub async fn sync_active_dialogs/);
    assert.match(commands, /Channel<\s*SyncProgressEvent\s*>/);
  });

  test('T1-F7-05 [F7] cargo test active_filter executes >=1 passing test', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'active_filter');
    assert(res.totalPassed >= 1);
  });

  // ---------------- F8: Offline SQLite Cache & <100ms 5k Filtering ----------------
  test('T1-F8-01 [F8] db/store.rs targets %LOCALAPPDATA%\\tg-archive\\app.db with indexed schema', () => {
    const store = readProductFile('src-tauri/src/db/store.rs');
    assert.match(store, /LOCALAPPDATA/);
    assert.match(store, /tg-archive/);
    assert.match(store, /app\.db/);
    assert.match(store, /CREATE INDEX/);
  });

  test('T1-F8-02 [F8] cargo test db:: passes client/account/dialog/watermark/run CRUD tests', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'db::');
    assert(res.totalPassed >= 3, `expected >= 3 passing db:: tests, got ${res.totalPassed}`);
  });

  test('T1-F8-03 [F8] 5,000-dialog keyword query completes in < 100 ms in Rust store & SQLite', async () => {
    const res = runCargoTestFilter(srcTauriDir(), 'query_5000_dialogs_completes_under_100ms');
    assert.equal(res.totalPassed, 1);

    await withTempDir('t1-f8-kw', async (dir) => {
      const db = createSyntheticAppDb(path.join(dir, 'app.db'));
      try {
        const t0 = performance.now();
        const hits = querySyntheticAppDb(db, { keyword: 'Alpha-Sentinel' });
        const elapsed = performance.now() - t0;
        assert.equal(hits.length, 1);
        assert(elapsed < 100, `SQLite keyword query took ${elapsed.toFixed(2)} ms`);
      } finally {
        db.close();
      }
    });
  });

  test('T1-F8-04 [F8] 5,000-dialog folder + chat_types query completes in < 100 ms', () => {
    const store = readProductFile('src-tauri/src/db/store.rs');
    assert.match(store, /dialog_folders/);
    assert.match(store, /d\.chat_type\s+IN/);

    const res = runRustHarnessTest(TESTS_DIR, 'e2e_f8_folder_and_chat_types_5k_under_100ms');
    assert.equal(res.totalPassed, 1);
  });

  test('T1-F8-05 [F8] 5,000-dialog date-range query < 100 ms & query_cached_dialogs IPC contract', () => {
    const res = runRustHarnessTest(TESTS_DIR, 'e2e_f8_date_range_5k_under_100ms');
    assert.equal(res.totalPassed, 1);

    const commands = readProductFile('src-tauri/src/commands.rs');
    assert.match(commands, /pub async fn query_cached_dialogs/);
  });
}
