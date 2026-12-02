import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { TESTS_DIR, WORKSPACE_ROOT } from '../helpers/fixtures.mjs';
import {
  isPidAlive,
  runCargoTestFilter,
  runRustHarnessTest,
  runWorkspaceCommand,
  spawnDummyProcess,
} from '../helpers/proc_proxy.mjs';
import { validateDialogQueryFilter } from '../helpers/schema_validator.mjs';

export const SUITE_CASES = Object.freeze([
  // F1: Toolchain & Scaffolding Boundaries
  { id: 'T2-F1-01', tier: 2, feature: 'F1', description: 'Zero tdl crates or binaries in Cargo.toml and Cargo.lock (if present)' },
  { id: 'T2-F1-02', tier: 2, feature: 'F1', description: 'cargo clippy --all-targets -- -D warnings enforces zero Rust Edition 2024 lints' },
  { id: 'T2-F1-03', tier: 2, feature: 'F1', description: 'tsconfig.json enforces strict=true and tsc --noEmit passes with zero errors' },
  { id: 'T2-F1-04', tier: 2, feature: 'F1', description: 'tauri.conf.json sets minWidth>=1024, minHeight>=680, and neutral non-empty window title' },
  { id: 'T2-F1-05', tier: 2, feature: 'F1', description: 'Cargo.toml preserves grammers-session default-features=false and rusqlite bundled feature' },

  // F2: tdata Bridge Boundaries
  { id: 'T2-F2-01', tier: 2, feature: 'F2', description: 'Corrupt or truncated key_datas returns structured UiError without panic (cargo test tdata_bridge)' },
  { id: 'T2-F2-02', tier: 2, feature: 'F2', description: 'Unsupported DC ID returns structured error without unwrap() panic' },
  { id: 'T2-F2-03', tier: 2, feature: 'F2', description: 'Zero-account tdata directory maps cleanly to NoAccounts or empty slot list without crash' },
  { id: 'T2-F2-04', tier: 2, feature: 'F2', description: 'Missing tdata directory returns KeyFileNotFound / NotFound UiError cleanly' },
  { id: 'T2-F2-05', tier: 2, feature: 'F2', description: 'Non-UTF8 / CJK / space-containing tdata paths handled cleanly via PathBuf/Path' },

  // F3: Local Passcode Boundaries
  { id: 'T2-F3-01', tier: 2, feature: 'F3', description: 'Empty passcode "" rejected cleanly without panic (cargo test passcode)' },
  { id: 'T2-F3-02', tier: 2, feature: 'F3', description: 'Wrong passcode maps to InvalidPasscode without crash or permanent lockout' },
  { id: 'T2-F3-03', tier: 2, feature: 'F3', description: 'Repeated failed unlock attempts stay purely in memory' },
  { id: 'T2-F3-04', tier: 2, feature: 'F3', description: 'Unlocking a non-passcode-protected client is idempotent and safe' },
  { id: 'T2-F3-05', tier: 2, feature: 'F3', description: 'Static & DB schema audit confirms zero passcode/auth_key persistence in db/store.rs and models.rs' },

  // F4: Discovery Boundaries
  { id: 'T2-F4-01', tier: 2, feature: 'F4', description: 'Renamed executable with -workdir argument discovered accurately (cargo test discovery)' },
  { id: 'T2-F4-02', tier: 2, feature: 'F4', description: 'Broken or malformed .lnk shortcut skipped gracefully without aborting scan' },
  { id: 'T2-F4-03', tier: 2, feature: 'F4', description: 'Recursive directory scan enforces depth <= 3 cap and avoids symlink loops' },
  { id: 'T2-F4-04', tier: 2, feature: 'F4', description: 'Duplicate discovery sources targeting same canonical tdata path deduplicate to 1 client' },
  { id: 'T2-F4-05', tier: 2, feature: 'F4', description: 'Non-existent add_scan_root path returns clean error without crash' },

  // F5: Process Guard Boundaries
  { id: 'T2-F5-01', tier: 2, feature: 'F5', description: 'Unrelated running PID / second client stays untouched during target lease (cargo test process_guard)' },
  { id: 'T2-F5-02', tier: 2, feature: 'F5', description: 'Hung process timeout fallback after WM_CLOSE handled cleanly' },
  { id: 'T2-F5-03', tier: 2, feature: 'F5', description: 'Missing exe_path (None) skips relaunch gracefully without panic' },
  { id: 'T2-F5-04', tier: 2, feature: 'F5', description: 'Concurrent per-client mutex acquisitions serialize cleanly across tasks' },
  { id: 'T2-F5-05', tier: 2, feature: 'F5', description: 'Client exiting externally before ClientSessionLease drop cleans up cleanly' },

  // F6: Proxy & Relay Boundaries
  { id: 'T2-F6-01', tier: 2, feature: 'F6', description: 'ProxyEnable = 0 ignores stale ProxyServer and falls back to Direct (cargo test proxy)' },
  { id: 'T2-F6-02', tier: 2, feature: 'F6', description: 'Bare host:port ProxyServer normalized to HTTP CONNECT relay' },
  { id: 'T2-F6-03', tier: 2, feature: 'F6', description: 'Multi-protocol ProxyServer (http=...;socks=...) parsed accurately' },
  { id: 'T2-F6-04', tier: 2, feature: 'F6', description: 'ProxyOverride (<local>;127.0.0.1) bypasses proxy for local addresses' },
  { id: 'T2-F6-05', tier: 2, feature: 'F6', description: 'Invalid custom proxy URL rejected with clear ProxyConfig / UiError' },

  // F7: Live Sync & Three-Stage Pruning Boundaries
  { id: 'T2-F7-01', tier: 2, feature: 'F7', description: 'start_ts > end_ts date range rejected cleanly with InvalidInput / UiError (cargo test active_filter)' },
  { id: 'T2-F7-02', tier: 2, feature: 'F7', description: 'Single-second boundary start_ts == end_ts includes exact-timestamp dialog' },
  { id: 'T2-F7-03', tier: 2, feature: 'F7', description: 'Empty folder list and Unicode/emoji TextWithEntities titles handled safely' },
  { id: 'T2-F7-04', tier: 2, feature: 'F7', description: 'Dialog with last_message_at == 0 handled without underflow or panic' },
  { id: 'T2-F7-05', tier: 2, feature: 'F7', description: 'Dialog with GetDialogs date > end_ts triggers GetHistory(offset_date = end_ts + 1, limit = 1) probe' },

  // F8: SQLite Cache & Query Boundaries
  { id: 'T2-F8-01', tier: 2, feature: 'F8', description: 'Empty app.db query returns [] cleanly (cargo test db::)' },
  { id: 'T2-F8-02', tier: 2, feature: 'F8', description: 'Keyword containing %, _, \\, quotes is SQL-injection-safe & escaped properly' },
  { id: 'T2-F8-03', tier: 2, feature: 'F8', description: 'Unicode/CJK keyword query over 5,000+ rows executes in < 100 ms' },
  { id: 'T2-F8-04', tier: 2, feature: 'F8', description: 'Multi-account + multi-chat_type empty intersection returns [] cleanly in < 100 ms' },
  { id: 'T2-F8-05', tier: 2, feature: 'F8', description: 'Corrupt or locked SQLite DB file returns clean Database UiError without panic' },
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

function stripRustCommentsAndTests(src) {
  const testIdx = src.indexOf('#[cfg(test)]');
  const prod = testIdx === -1 ? src : src.slice(0, testIdx);
  return prod.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/[^\n]*/g, '');
}

if (process.env.TG_ARCHIVE_E2E_LIST_ONLY !== '1') {
  // ---------------- F1 Boundaries ----------------
  test('T2-F1-01 [F1] Zero tdl crates or binaries in Cargo.toml and Cargo.lock', () => {
    const cargo = readProductFile('src-tauri/Cargo.toml');
    assert.doesNotMatch(cargo, /\btdl\b/i);
    const lockPath = path.join(WORKSPACE_ROOT, 'src-tauri', 'Cargo.lock');
    if (fs.existsSync(lockPath)) {
      const lockText = fs.readFileSync(lockPath, 'utf8');
      assert.doesNotMatch(lockText, /name\s*=\s*"tdl[^"]*"/i);
    }
  });

  test('T2-F1-02 [F1] cargo clippy --all-targets -- -D warnings passes strictly', () => {
    const res = runWorkspaceCommand(
      'cargo',
      ['clippy', '--all-targets', '--', '-D', 'warnings'],
      { cwd: srcTauriDir() },
    );
    assert.equal(res.status, 0, `clippy -D warnings failed:\n${res.stdout}\n${res.stderr}`);
  });

  test('T2-F1-03 [F1] tsconfig.json sets strict=true and tsc --noEmit passes', () => {
    const tsconfig = JSON.parse(readProductFile('tsconfig.json'));
    assert.equal(tsconfig?.compilerOptions?.strict, true);
    assert.equal(tsconfig?.compilerOptions?.noUnusedLocals, true);
    const tsc = runWorkspaceCommand('pnpm', ['exec', 'tsc', '--noEmit'], { cwd: WORKSPACE_ROOT });
    assert.equal(tsc.status, 0, `tsc failed:\n${tsc.stdout}\n${tsc.stderr}`);
  });

  test('T2-F1-04 [F1] tauri.conf.json window minWidth>=1024, minHeight>=680, neutral title', () => {
    const conf = JSON.parse(readProductFile('src-tauri/tauri.conf.json'));
    const win = conf?.app?.windows?.[0];
    assert(win && win.minWidth >= 1024 && win.minHeight >= 680);
    assert(typeof win.title === 'string' && win.title.trim().length > 0);
  });

  test('T2-F1-05 [F1] Cargo.toml keeps grammers-session default-features=false & rusqlite bundled', () => {
    const cargo = readProductFile('src-tauri/Cargo.toml');
    assert.match(cargo, /grammers-session\s*=\s*\{[^}]*default-features\s*=\s*false/);
    assert.match(cargo, /rusqlite\s*=\s*\{[^}]*features\s*=\s*\[[^\]]*"bundled"/);
  });

  // ---------------- F2 Boundaries ----------------
  test('T2-F2-01 [F2] Corrupt/truncated key_datas handled via UiError without panic', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'handles_missing_and_corrupted_key_datas');
    assert.equal(res.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f2_truncated_key_datas_and_empty_passcode');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F2-02 [F2] Unsupported DC ID handled cleanly without unwrap() panic', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'rejects_zero_auth_key_invalid_dc_and_invalid_user_id',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F2-03 [F2] Zero-account tdata directory yields NoAccounts cleanly', () => {
    const unitRes = runCargoTestFilter(srcTauriDir(), 'zero_account_tdata_maps_to_no_accounts');
    assert.equal(unitRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f2_zero_account_tdata_returns_no_accounts');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F2-04 [F2] Non-existent tdata path returns structured KeyFileNotFound/NotFound error', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'handles_missing_and_corrupted_key_datas');
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F2-05 [F2] Non-UTF8/CJK/space-containing tdata paths handled via Path/PathBuf', () => {
    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f2_cjk_space_and_non_utf8_tdata_path');
    assert.equal(probe.totalPassed, 1);
  });

  // ---------------- F3 Boundaries ----------------
  test('T2-F3-01 [F3] Empty passcode "" rejected cleanly without panic', () => {
    const unitRes = runCargoTestFilter(
      srcTauriDir(),
      'unlock_and_lock_client_passcode_handles_locked_and_unlocked_tdata',
    );
    assert.equal(unitRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f2_truncated_key_datas_and_empty_passcode');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F3-02 [F3] Wrong passcode returns InvalidPasscode without crash or permanent lockout', () => {
    const rustErr = runRustHarnessTest(TESTS_DIR, 'e2e_f3_invalid_passcode_ui_error');
    assert.equal(rustErr.totalPassed, 1);

    const res = runCargoTestFilter(srcTauriDir(), 'passcode');
    assert(res.totalPassed >= 1);
  });

  test('T2-F3-03 [F3] Repeated failed unlock attempts remain purely in memory', () => {
    const unitRes = runCargoTestFilter(
      srcTauriDir(),
      'unlock_and_lock_client_passcode_handles_locked_and_unlocked_tdata',
    );
    assert.equal(unitRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f3_repeated_wrong_passcode_in_memory_only');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F3-04 [F3] Unlocking non-passcode client is idempotent/safe', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'unlock_and_lock_client_passcode_handles_locked_and_unlocked_tdata',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F3-05 [F3] Static & DB schema audit confirms zero passcode/auth_key persistence', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'schema_migration_sets_version_and_contains_zero_secret_columns',
    );
    assert.equal(res.totalPassed, 1);

    const diskRes = runRustHarnessTest(TESTS_DIR, 'e2e_f3_schema_has_zero_secret_columns_on_disk');
    assert.equal(diskRes.totalPassed, 1);

    const storeProd = stripRustCommentsAndTests(readProductFile('src-tauri/src/db/store.rs'));
    const modelsProd = stripRustCommentsAndTests(readProductFile('src-tauri/src/models.rs'));
    assert.doesNotMatch(storeProd, /auth_key|passcode_plain|password_hash/i);
    assert.doesNotMatch(modelsProd, /auth_key|passcode_plain|password_hash/i);

    const ddlBlocks = storeProd.match(/CREATE TABLE[\s\S]*?\);/gi) || [];
    assert(ddlBlocks.length > 0, 'store.rs must define CREATE TABLE DDL blocks');
    for (const ddl of ddlBlocks) {
      assert.doesNotMatch(
        ddl,
        /\b(auth_key|auth_key_bytes|passcode|passcode_plain|password_hash|secret_key|private_key)\b/i,
      );
    }
  });

  // ---------------- F4 Boundaries ----------------
  test('T2-F4-01 [F4] Renamed executable with -workdir discovered accurately', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'parses_workdir_variants_and_resolves_renamed_and_workdir_processes',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F4-02 [F4] Broken .lnk shortcut skipped gracefully without aborting scan', () => {
    const unitRes = runCargoTestFilter(
      srcTauriDir(),
      'rejects_malformed_and_truncated_inputs_without_panicking',
    );
    assert.equal(unitRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f4_broken_lnk_skipped_in_scan');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F4-03 [F4] Recursive directory scan enforces depth <= 3 cap & loop safety', () => {
    const depthRes = runCargoTestFilter(
      srcTauriDir(),
      'scans_appdata_lnk_and_depth_limited_roots_with_dedup',
    );
    assert.equal(depthRes.totalPassed, 1);

    const loopRes = runCargoTestFilter(srcTauriDir(), 'skips_ntfs_junction_loops_in_scan_roots');
    assert.equal(loopRes.totalPassed, 1);
  });

  test('T2-F4-04 [F4] Duplicate sources pointing to same canonical tdata deduplicate to 1 client', () => {
    const dedupRes = runCargoTestFilter(
      srcTauriDir(),
      'scans_appdata_lnk_and_depth_limited_roots_with_dedup',
    );
    assert.equal(dedupRes.totalPassed, 1);

    const normRes = runCargoTestFilter(
      srcTauriDir(),
      'path_normalization_and_client_id_are_deterministic',
    );
    assert.equal(normRes.totalPassed, 1);
  });

  test('T2-F4-05 [F4] Non-existent add_scan_root returns clean error without crash', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'add_scan_root_validation_rejects_empty_missing_and_file_paths',
    );
    assert.equal(res.totalPassed, 1);
  });

  // ---------------- F5 Boundaries ----------------
  test('T2-F5-01 [F5] Unrelated running PID / second client untouched during target lease', async () => {
    const res = runCargoTestFilter(srcTauriDir(), 'process_guard');
    assert(res.totalPassed >= 1);

    const p1 = await spawnDummyProcess({ args: ['-workdir', 'iso_target'] });
    const p2 = await spawnDummyProcess({ args: ['-workdir', 'iso_unrelated'] });
    try {
      await p1.requestGracefulExit(2000);
      assert.equal(isPidAlive(p1.pid), false);
      assert.equal(isPidAlive(p2.pid), true);
    } finally {
      await p1.forceKill();
      await p2.forceKill();
    }
  });

  test('T2-F5-02 [F5] Hung process timeout fallback after WM_CLOSE handled cleanly', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'win32_window_closer_handles_wm_close_tray_fallback_and_hang',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F5-03 [F5] Missing exe_path (None) skips relaunch gracefully without panic', () => {
    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f5_missing_exe_path_handling');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F5-04 [F5] Concurrent mutex acquisitions on same tdata_path serialize cleanly', () => {
    const unitRes = runCargoTestFilter(
      srcTauriDir(),
      'cancellation_during_tcp_drain_still_relaunches_and_mutex_serializes',
    );
    assert.equal(unitRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f5_concurrent_acquire_serializes');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F5-05 [F5] Client exiting externally before ClientSessionLease drop cleans up cleanly', () => {
    const unitRes = runCargoTestFilter(
      srcTauriDir(),
      'release_without_running_process_is_noop_and_explicit_release_relaunches_once',
    );
    assert.equal(unitRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f5_external_exit_and_lease_drop_cleanup');
    assert.equal(probe.totalPassed, 1);
  });

  // ---------------- F6 Boundaries ----------------
  test('T2-F6-01 [F6] ProxyEnable=0 ignores stale ProxyServer & uses Direct', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'proxy');
    assert(res.totalPassed >= 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f6_proxy_direct_and_socks5_resolution');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F6-02 [F6] Bare host:port ProxyServer normalized to HTTP CONNECT relay', () => {
    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f6_bare_host_port_http_connect_relay');
    assert.equal(probe.totalPassed, 1);

    const unitRes = runCargoTestFilter(
      srcTauriDir(),
      'e2e_loopback_socks5_to_http_connect_relay_handles_auth_targets_trailing_and_drop',
    );
    assert.equal(unitRes.totalPassed, 1);
  });

  test('T2-F6-03 [F6] Multi-protocol ProxyServer (http=...;socks=...) parsed accurately', () => {
    const unitRes = runCargoTestFilter(srcTauriDir(), 'parses_windows_proxy_server_formats');
    assert.equal(unitRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f6_proxy_direct_and_socks5_resolution');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F6-04 [F6] ProxyOverride (<local>;127.0.0.1) bypasses proxy for local addresses', () => {
    const evalRes = runCargoTestFilter(srcTauriDir(), 'evaluates_proxy_override_and_pac_directives');
    assert.equal(evalRes.totalPassed, 1);

    const resolveRes = runCargoTestFilter(
      srcTauriDir(),
      'resolves_direct_system_override_pac_and_env_without_credential_leaks',
    );
    assert.equal(resolveRes.totalPassed, 1);
  });

  test('T2-F6-05 [F6] Invalid custom proxy URL rejected with clear ProxyConfig / UiError', () => {
    const parseRes = runCargoTestFilter(
      srcTauriDir(),
      'parses_custom_and_env_schemes_and_rejects_malformed_urls',
    );
    assert.equal(parseRes.totalPassed, 1);

    const cmdRes = runCargoTestFilter(
      srcTauriDir(),
      'update_client_settings_validates_name_and_proxy_without_credential_leaks',
    );
    assert.equal(cmdRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f6_invalid_proxy_url_ui_error');
    assert.equal(probe.totalPassed, 1);
  });

  // ---------------- F7 Boundaries ----------------
  test('T2-F7-01 [F7] start_ts > end_ts rejected cleanly with InvalidInput / UiError', () => {
    assert.throws(
      () =>
        validateDialogQueryFilter({
          account_ids: [],
          start_ts: 2000,
          end_ts: 1000,
          chat_types: [],
          folder: null,
          keyword: null,
        }),
      /start_ts must be <= end_ts/,
    );
    const res = runCargoTestFilter(srcTauriDir(), 'active_filter');
    assert(res.totalPassed >= 1);
  });

  test('T2-F7-02 [F7] Single-second boundary start_ts == end_ts includes exact-timestamp dialog', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'active_filter');
    assert(res.totalPassed >= 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f7_exact_ts_and_zero_ts_store_boundaries');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F7-03 [F7] Empty folder list & Unicode/emoji TextWithEntities folder titles handled safely', () => {
    const unitRes = runCargoTestFilter(
      srcTauriDir(),
      'folder_spec_evaluates_all_five_chat_types_and_flags',
    );
    assert.equal(unitRes.totalPassed, 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f7_empty_and_unicode_emoji_folder_titles');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F7-04 [F7] Dialog with last_message_at == 0 handled cleanly without underflow/panic', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'active_filter');
    assert(res.totalPassed >= 1);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f7_exact_ts_and_zero_ts_store_boundaries');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F7-05 [F7] Dialog with GetDialogs date > end_ts triggers GetHistory boundary probe', () => {
    const pruningRes = runCargoTestFilter(srcTauriDir(), 'three_stage_pruning_classifies_all_boundaries');
    assert.equal(pruningRes.totalPassed, 1);

    const probeRes = runCargoTestFilter(
      srcTauriDir(),
      'evaluate_boundary_probe_and_offset_date_handle_edge_cases',
    );
    assert.equal(probeRes.totalPassed, 1);

    const harnessProbe = runRustHarnessTest(TESTS_DIR, 'e2e_f7_active_filter_pruning_and_folder_rules');
    assert.equal(harnessProbe.totalPassed, 1);
  });

  // ---------------- F8 Boundaries ----------------
  test('T2-F8-01 [F8] Empty app.db query returns [] cleanly (cargo test db::)', () => {
    const res = runCargoTestFilter(srcTauriDir(), 'db::');
    assert(res.totalPassed >= 3);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f8_empty_db_returns_empty');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F8-02 [F8] Keyword with %, _, \\, quotes is SQL-injection-safe & escaped properly', () => {
    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f8_keyword_special_chars_and_sqli_safe');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F8-03 [F8] Unicode/CJK keyword query over 5,000+ rows executes in < 100 ms', () => {
    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f8_cjk_keyword_5k_under_100ms');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F8-04 [F8] Multi-account + multi-chat_type empty intersection returns [] in < 100 ms', () => {
    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f8_disjoint_multi_filter_5k_under_100ms');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F8-05 [F8] Corrupt or locked SQLite DB file returns clean error without panic', () => {
    const errRs = readProductFile('src-tauri/src/error.rs');
    assert.match(errRs, /Database\(#\[from\]\s*rusqlite::Error\)/);
    assert.match(errRs, /database_error/);

    const probe = runRustHarnessTest(TESTS_DIR, 'e2e_f8_corrupt_db_returns_database_ui_error');
    assert.equal(probe.totalPassed, 1);
  });
}
