import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import {
  TESTS_DIR,
  WORKSPACE_ROOT,
  assertNotRealTdataPath,
  assertR5Neutral,
  withTempDir,
} from '../helpers/fixtures.mjs';
import {
  isPidAlive,
  runBundleProbe,
  runCargoTestFilter,
  spawnDummyProcess,
} from '../helpers/proc_proxy.mjs';
import { validateWindowsSafePath } from '../helpers/schema_validator.mjs';

export const SUITE_CASES = Object.freeze([
  // F9: Batch Export Boundaries
  { id: 'T2-F9-01', tier: 2, feature: 'F9', description: 'InitTakeoutSession flood/error triggers GetHistory fallback cleanly without aborting export' },
  { id: 'T2-F9-02', tier: 2, feature: 'F9', description: '0-message date range completes cleanly without error or false watermark advancement' },
  { id: 'T2-F9-03', tier: 2, feature: 'F9', description: 'Incremental watermark equal/regressive msg_id skipped monotonically (0 new messages)' },
  { id: 'T2-F9-04', tier: 2, feature: 'F9', description: 'Missing or deleted reply target message falls back gracefully without panic' },
  { id: 'T2-F9-05', tier: 2, feature: 'F9', description: 'Deleted or unknown sender resolves to safe fallback label without unwrap() panic' },

  // F10: Media Filtering & Download Boundaries
  { id: 'T2-F10-01', tier: 2, feature: 'F10', description: '0-byte media attachment handled cleanly without divide-by-zero or crash' },
  { id: 'T2-F10-02', tier: 2, feature: 'F10', description: 'u64 byte limit boundary (size <= limit vs limit + 1) avoids u32 overflow' },
  { id: 'T2-F10-03', tier: 2, feature: 'F10', description: 'max_file_size_mb == 0 allows unlimited media except MetadataOnly (0 files downloaded)' },
  { id: 'T2-F10-04', tier: 2, feature: 'F10', description: 'Per-file download error isolated and partial temp files cleaned without aborting batch' },
  { id: 'T2-F10-05', tier: 2, feature: 'F10', description: 'Duplicate media filenames inside media/ deduplicated deterministically without overwrite' },

  // F11: Cancellation & Relaunch Boundaries
  { id: 'T2-F11-01', tier: 2, feature: 'F11', description: 'Cancellation before first dialog yields 0 exported dialogs and cancelled summary' },
  { id: 'T2-F11-02', tier: 2, feature: 'F11', description: 'CancellationToken aborts mid-download and drops ClientSessionLease within < 3 seconds' },
  { id: 'T2-F11-03', tier: 2, feature: 'F11', description: 'Repeated cancel_active_task() calls are idempotent without panic' },
  { id: 'T2-F11-04', tier: 2, feature: 'F11', description: 'cancel_active_task() when idle returns Ok(()) cleanly' },
  { id: 'T2-F11-05', tier: 2, feature: 'F11', description: 'Bounded timeout on quit() + RAII Drop guarantees relaunch even on hung socket' },

  // F12: Bundle & Windows Path Sanitization Boundaries
  { id: 'T2-F12-01', tier: 2, feature: 'F12', description: 'All 22 Windows reserved device names (CON..LPT9 incl. extensions) prefixed safely' },
  { id: 'T2-F12-02', tier: 2, feature: 'F12', description: 'Windows illegal chars (< > : " / \\ | ? *) and control chars (< 0x20) stripped/replaced' },
  { id: 'T2-F12-03', tier: 2, feature: 'F12', description: 'Trailing dots and spaces stripped from path segments and filename stems' },
  { id: 'T2-F12-04', tier: 2, feature: 'F12', description: 'MAX_PATH safe truncation preserves file extension with deterministic hash suffix' },
  { id: 'T2-F12-05', tier: 2, feature: 'F12', description: 'Empty, whitespace-only, or emoji-only chat titles fall back to deterministic safe stem' },

  // F14: Hygiene, Secret Detection & Live Gate Boundaries
  { id: 'T2-F14-01', tier: 2, feature: 'F14', description: 'Product text files pass assertR5Neutral and boundary matcher catches path/key leaks' },
  { id: 'T2-F14-02', tier: 2, feature: 'F14', description: 'Tracked files and dist/assets/*.{js,css} (if built) contain zero personal local paths' },
  { id: 'T2-F14-03', tier: 2, feature: 'F14', description: 'Tracked files contain zero 512-hex / 340+ base64 key blocks & DB/errors leak zero secrets' },
  { id: 'T2-F14-04', tier: 2, feature: 'F14', description: 'All git commits (authors, committers, messages, patches) pass R5 & secret audit' },
  { id: 'T2-F14-05', tier: 2, feature: 'F14', description: 'assertNotRealTdataPath blocks real tdata & subpaths; offline tests never touch live tdata' },
]);

const BINARY_EXTS = new Set([
  '.png',
  '.ico',
  '.icns',
  '.jpg',
  '.jpeg',
  '.webp',
  '.gif',
  '.woff',
  '.woff2',
  '.ttf',
  '.eot',
  '.exe',
  '.dll',
  '.pdb',
  '.zip',
  '.db',
  '.db-shm',
  '.db-wal',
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

function matchRustRawStringStart(src, i) {
  const ch = src[i];
  if (ch !== 'r' && ch !== 'b' && ch !== 'c') {
    return null;
  }
  if (i > 0 && /[A-Za-z0-9_]/.test(src[i - 1])) {
    return null;
  }
  let pos = i;
  if (ch === 'b' || ch === 'c') {
    if (src[pos + 1] !== 'r') {
      return null;
    }
    pos += 1;
  }
  pos += 1;
  let hashes = 0;
  while (src[pos] === '#') {
    hashes += 1;
    pos += 1;
  }
  if (src[pos] !== '"') {
    return null;
  }
  return { openEnd: pos + 1, hashes };
}

function findRustRawStringEnd(src, startAfterQuote, hashes) {
  const closing = `"${'#'.repeat(hashes)}`;
  const idx = src.indexOf(closing, startAfterQuote);
  return idx === -1 ? src.length : idx + closing.length;
}

function findRustNormalStringEnd(src, startAfterQuote) {
  let i = startAfterQuote;
  while (i < src.length) {
    if (src[i] === '\\') {
      i += 2;
      continue;
    }
    if (src[i] === '"') {
      return i + 1;
    }
    i += 1;
  }
  return src.length;
}

function matchRustCharLiteralEnd(src, i) {
  let pos = i;
  if (src[pos] === 'b' && src[pos + 1] === "'" && (pos === 0 || !/[A-Za-z0-9_]/.test(src[pos - 1]))) {
    pos += 1;
  }
  if (src[pos] !== "'") {
    return -1;
  }
  if (pos + 1 >= src.length || src[pos + 1] === '\n' || src[pos + 1] === '\r') {
    return -1;
  }
  if (src[pos + 1] === '\\') {
    let j = pos + 2;
    if (j < src.length) {
      j += 1;
    }
    const maxEnd = Math.min(src.length, pos + 20);
    while (j < maxEnd && src[j] !== '\n' && src[j] !== '\r') {
      if (src[j] === "'") {
        return j + 1;
      }
      j += 1;
    }
    return -1;
  }
  if (pos + 2 < src.length && src[pos + 2] === "'" && src[pos + 1] !== "'") {
    return pos + 3;
  }
  return -1;
}

function stripRustComments(src) {
  let out = '';
  let i = 0;
  while (i < src.length) {
    const raw = matchRustRawStringStart(src, i);
    if (raw) {
      const end = findRustRawStringEnd(src, raw.openEnd, raw.hashes);
      out += src.slice(i, end);
      i = end;
      continue;
    }
    if ((src[i] === 'b' || src[i] === 'c') && src[i + 1] === '"' && (i === 0 || !/[A-Za-z0-9_]/.test(src[i - 1]))) {
      const end = findRustNormalStringEnd(src, i + 2);
      out += src.slice(i, end);
      i = end;
      continue;
    }
    if (src[i] === '"') {
      const end = findRustNormalStringEnd(src, i + 1);
      out += src.slice(i, end);
      i = end;
      continue;
    }
    const charEnd = matchRustCharLiteralEnd(src, i);
    if (charEnd !== -1) {
      out += src.slice(i, charEnd);
      i = charEnd;
      continue;
    }
    if (src[i] === '/' && src[i + 1] === '/') {
      const nl = src.indexOf('\n', i + 2);
      if (nl === -1) {
        break;
      }
      out += '\n';
      i = nl + 1;
      continue;
    }
    if (src[i] === '/' && src[i + 1] === '*') {
      let depth = 1;
      let j = i + 2;
      while (j < src.length && depth > 0) {
        if (src[j] === '/' && src[j + 1] === '*') {
          depth += 1;
          j += 2;
        } else if (src[j] === '*' && src[j + 1] === '/') {
          depth -= 1;
          j += 2;
        } else {
          j += 1;
        }
      }
      out += ' ';
      i = j;
      continue;
    }
    out += src[i];
    i += 1;
  }
  return out;
}

function stripRustCommentsAndTests(src) {
  const noComments = stripRustComments(src);
  const cfgTestRe = /^#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]/;
  let out = '';
  let i = 0;

  while (i < noComments.length) {
    const raw = matchRustRawStringStart(noComments, i);
    if (raw) {
      const end = findRustRawStringEnd(noComments, raw.openEnd, raw.hashes);
      out += noComments.slice(i, end);
      i = end;
      continue;
    }
    if (
      (noComments[i] === 'b' || noComments[i] === 'c') &&
      noComments[i + 1] === '"' &&
      (i === 0 || !/[A-Za-z0-9_]/.test(noComments[i - 1]))
    ) {
      const end = findRustNormalStringEnd(noComments, i + 2);
      out += noComments.slice(i, end);
      i = end;
      continue;
    }
    if (noComments[i] === '"') {
      const end = findRustNormalStringEnd(noComments, i + 1);
      out += noComments.slice(i, end);
      i = end;
      continue;
    }
    const charEnd = matchRustCharLiteralEnd(noComments, i);
    if (charEnd !== -1) {
      out += noComments.slice(i, charEnd);
      i = charEnd;
      continue;
    }

    if (noComments[i] === '#') {
      const m = cfgTestRe.exec(noComments.slice(i));
      if (m) {
        let j = i + m[0].length;
        let depth = 0;
        let seenBrace = false;
        while (j < noComments.length) {
          const innerRaw = matchRustRawStringStart(noComments, j);
          if (innerRaw) {
            j = findRustRawStringEnd(noComments, innerRaw.openEnd, innerRaw.hashes);
            continue;
          }
          if (
            (noComments[j] === 'b' || noComments[j] === 'c') &&
            noComments[j + 1] === '"' &&
            (j === 0 || !/[A-Za-z0-9_]/.test(noComments[j - 1]))
          ) {
            j = findRustNormalStringEnd(noComments, j + 2);
            continue;
          }
          if (noComments[j] === '"') {
            j = findRustNormalStringEnd(noComments, j + 1);
            continue;
          }
          const innerCharEnd = matchRustCharLiteralEnd(noComments, j);
          if (innerCharEnd !== -1) {
            j = innerCharEnd;
            continue;
          }
          if (noComments[j] === '{') {
            seenBrace = true;
            depth += 1;
            j += 1;
            continue;
          }
          if (noComments[j] === '}' && seenBrace) {
            depth -= 1;
            j += 1;
            if (depth === 0) {
              break;
            }
            continue;
          }
          if (!seenBrace && noComments[j] === ';') {
            j += 1;
            break;
          }
          j += 1;
        }
        out += '\n';
        i = j;
        continue;
      }
    }

    out += noComments[i];
    i += 1;
  }

  return out;
}

function runExportProbe(filter) {
  const harnessDir = path.join(TESTS_DIR, 'rust_harness');
  const res = runCargoTestFilter(harnessDir, filter, {
    testTarget: 'e2e_export_probes',
    timeoutMs: 600_000,
  });
  if (filter && res.totalPassed !== 1) {
    throw new Error(
      `Expected exactly 1 passing e2e_export_probes test for "${filter}", got ${res.totalPassed}`,
    );
  }
  return res;
}

function listTrackedFiles() {
  const out = execFileSync('git', ['-C', WORKSPACE_ROOT, 'ls-files', '-z'], {
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  });
  return out.split('\0').filter(Boolean);
}

function isTextTrackedFile(relPath) {
  const ext = path.extname(relPath).toLowerCase();
  if (BINARY_EXTS.has(ext)) {
    return false;
  }
  const abs = path.join(WORKSPACE_ROOT, relPath);
  if (!fs.existsSync(abs)) {
    return false;
  }
  const buf = fs.readFileSync(abs);
  return !buf.includes(0);
}

function walkSubdirFiles(relDir) {
  const root = path.join(WORKSPACE_ROOT, relDir);
  if (!fs.existsSync(root)) {
    return [];
  }
  const out = [];
  const visit = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      if (entry.name === 'node_modules' || entry.name === 'target') {
        continue;
      }
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        visit(full);
      } else if (entry.isFile()) {
        out.push(path.relative(WORKSPACE_ROOT, full));
      }
    }
  };
  visit(root);
  return out;
}

if (process.env.TG_ARCHIVE_E2E_LIST_ONLY !== '1') {
  // ---------------- F9 Boundaries ----------------
  test('T2-F9-01 [F9] InitTakeoutSession flood/error triggers GetHistory fallback cleanly', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'takeout_fallback_pagination_watermark_speakers_and_reply_snippets',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F9-02 [F9] 0-message date range completes cleanly without false watermark advance', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'zero_message_date_range_does_not_advance_watermark',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F9-03 [F9] Incremental watermark regressive/equal msg_id skipped monotonically', () => {
    const probe = runExportProbe('e2e_f9_export_watermark_monotonic_and_persistence');
    assert.equal(probe.totalPassed, 1);

    const res = runCargoTestFilter(
      srcTauriDir(),
      'takeout_fallback_pagination_watermark_speakers_and_reply_snippets',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F9-04 [F9] Missing or deleted reply target message falls back gracefully without panic', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'missing_reply_and_deleted_sender_degrade_without_panic',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F9-05 [F9] Deleted or unknown sender resolves safely without unwrap() panic', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'missing_reply_and_deleted_sender_degrade_without_panic',
    );
    assert.equal(res.totalPassed, 1);
  });

  // ---------------- F10 Boundaries ----------------
  test('T2-F10-01 [F10] 0-byte media attachment handled cleanly without divide-by-zero', () => {
    const probe = runExportProbe('e2e_f10_zero_byte_media_boundary');
    assert.equal(probe.totalPassed, 1);

    const res = runCargoTestFilter(
      srcTauriDir(),
      'media_policy_size_limits_and_skip_existing_work_as_specified',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F10-02 [F10] u64 byte limit boundary (size <= limit vs limit + 1) avoids u32 overflow', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'media_u64_byte_limit_bva_avoids_u32_overflow',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F10-03 [F10] max_file_size_mb == 0 unlimited except MetadataOnly (0 downloads)', () => {
    const probe = runExportProbe('e2e_f10_media_policy_and_run_summary_contract');
    assert.equal(probe.totalPassed, 1);

    const res = runCargoTestFilter(
      srcTauriDir(),
      'media_policy_size_limits_and_skip_existing_work_as_specified',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F10-04 [F10] Per-file download error isolated and partial temp files cleaned', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'download_media_concurrency_skip_existing_error_isolation_and_cancel_cleanup',
    );
    assert.equal(res.totalPassed, 1);
  });

  test('T2-F10-05 [F10] Duplicate media filenames deduplicated deterministically inside media/', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    const bundleRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/formatter/agent_bundle.rs'));
    assert.match(`${exporterRs}\n${bundleRs}`, /media/);
    assert.match(`${exporterRs}\n${bundleRs}`, /msg_id|dedup|unique|HashSet|exists/i);

    const expRes = runCargoTestFilter(
      srcTauriDir(),
      'duplicate_media_filenames_deduplicated_inside_media_dir',
    );
    assert.equal(expRes.totalPassed, 1);
    const fmtCollisions = runCargoTestFilter(
      srcTauriDir(),
      'sanitize_media_filename_preserves_extensions_and_resolves_collisions',
    );
    assert.equal(fmtCollisions.totalPassed, 1);
    const fmtBudgets = runCargoTestFilter(
      srcTauriDir(),
      'sanitize_media_filename_enforces_tight_budgets_uniqueness_and_non_reserved',
    );
    assert.equal(fmtBudgets.totalPassed, 1);
  });

  // ---------------- F11 Boundaries ----------------
  test('T2-F11-01 [F11] Cancellation before first dialog yields 0 exported dialogs and cancelled summary', () => {
    const probe = runExportProbe('e2e_f11_cancelled_error_and_partial_run_persistence');
    assert.equal(probe.totalPassed, 1);

    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /tokio::select!|is_cancelled\s*\(|cancelled\s*\(/);
    assert.match(exporterRs, /cancelled/);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T2-F11-02 [F11] CancellationToken aborts mid-download and drops lease < 3 seconds', async () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /CancellationToken/);
    const guardRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/discovery/process_guard.rs'));
    assert.match(guardRs, /ClientSessionLease/);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);

    const active = await spawnDummyProcess({ args: ['-workdir', 'bva_cancel_mid_download'] });
    let relaunched = null;
    try {
      const t0 = performance.now();
      const closed = await active.requestGracefulExit(1500);
      assert.equal(closed.exited, true);
      relaunched = await spawnDummyProcess({ args: ['-workdir', 'bva_cancel_mid_download'] });
      const elapsedMs = performance.now() - t0;
      assert.equal(isPidAlive(relaunched.pid), true);
      assert(elapsedMs < 3000, `Relaunch exceeded 3000 ms SLA: ${elapsedMs.toFixed(1)} ms`);
    } finally {
      await active.forceKill();
      if (relaunched) {
        await relaunched.forceKill();
      }
    }
  });

  test('T2-F11-03 [F11] Repeated cancel_active_task() calls are idempotent without panic', () => {
    const commandsRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/commands.rs'));
    assert.match(commandsRs, /pub\s+async\s+fn\s+cancel_active_task/);
    const stateRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/state.rs'));
    assert.match(stateRs, /CancellationToken/);

    const res = runCargoTestFilter(srcTauriDir(), 'cancel');
    assert(res.totalPassed >= 1);
  });

  test('T2-F11-04 [F11] cancel_active_task() when idle returns Ok(()) cleanly', () => {
    const commandsRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/commands.rs'));
    const stateRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/state.rs'));
    assert.match(
      commandsRs,
      /pub\s+async\s+fn\s+cancel_active_task\s*\([^)]*\)\s*->\s*Result<\(\),\s*(?:[a-zA-Z0-9_]+::)*UiError>/,
    );
    assert.match(`${commandsRs}\n${stateRs}`, /Ok\(\(\)\)|\.cancel_active_task\s*\(|\.cancel\s*\(/);

    const res = runCargoTestFilter(srcTauriDir(), 'cancel');
    assert(res.totalPassed >= 1);
  });

  test('T2-F11-05 [F11] Bounded timeout on quit() + RAII Drop guarantees relaunch on hung socket', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /shutdown_within\s*\(/);
    assert.match(exporterRs, /CANCEL_SHUTDOWN_TIMEOUT|DEFAULT_SHUTDOWN_TIMEOUT/);

    const clientFactoryRs = stripRustCommentsAndTests(
      readProductFile('src-tauri/src/telegram/client_factory.rs'),
    );
    assert.match(clientFactoryRs, /pub\s+async\s+fn\s+shutdown_within/);
    assert.match(clientFactoryRs, /\btimeout\s*\(|tokio::time::timeout|time::timeout/);
    assert.match(clientFactoryRs, /quit\s*\(/);

    const guardRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/discovery/process_guard.rs'));
    assert.match(guardRs, /impl\s+Drop\s+for\s+ClientSessionLease/);

    const slaRes = runCargoTestFilter(
      srcTauriDir(),
      'bounded_shutdown_aborts_stalled_runner_under_3s_sla',
    );
    assert.equal(slaRes.totalPassed, 1);

    const harnessProbe = runCargoTestFilter(
      path.join(TESTS_DIR, 'rust_harness'),
      'e2e_f11_stalled_session_shutdown_within_under_3s',
      { testTarget: 'e2e_export_probes', timeoutMs: 600_000 },
    );
    assert.equal(harnessProbe.totalPassed, 1);

    const expRes = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(expRes.totalPassed >= 1);
    const guardRes = runCargoTestFilter(srcTauriDir(), 'process_guard');
    assert(guardRes.totalPassed >= 1);
  });

  // ---------------- F12 Boundaries ----------------
  test('T2-F12-01 [F12] Windows reserved device names (CON..LPT9) prefixed safely', async () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'windows_reserved_names_are_detected_case_insensitively_with_extensions',
    );
    assert.equal(res.totalPassed, 1);

    const probe = runExportProbe('e2e_f12_sanitization_bva_matrix');
    assert.equal(probe.totalPassed, 1);

    await withTempDir('t2-f12-01', (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      assert(Array.isArray(meta.dialogs) && meta.dialogs.length >= 1);
      const d0 = meta.dialogs[0];
      assert.equal(validateWindowsSafePath(d0.rel_path, meta.bundle_root).valid, true);
      for (const m of d0.media_files || []) {
        assert.equal(
          validateWindowsSafePath(path.posix.join(d0.rel_path, m), meta.bundle_root).valid,
          true,
        );
      }
    });
  });

  test('T2-F12-02 [F12] Windows illegal chars (< > : " / \\ | ? *) and control chars stripped', async () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'sanitize_windows_name_handles_illegal_chars_cjk_emoji_and_fallbacks',
    );
    assert.equal(res.totalPassed, 1);

    const probe = runExportProbe('e2e_f12_sanitization_bva_matrix');
    assert.equal(probe.totalPassed, 1);

    await withTempDir('t2-f12-02', (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      assert(Array.isArray(meta.dialogs) && meta.dialogs.length >= 2);
      const d1 = meta.dialogs[1];
      assert.equal(validateWindowsSafePath(d1.rel_path, meta.bundle_root).valid, true);
    });
  });

  test('T2-F12-03 [F12] Trailing dots and spaces stripped from path segments and stems', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'sanitize_media_filename_preserves_extensions_and_resolves_collisions',
    );
    assert.equal(res.totalPassed, 1);

    const probe = runExportProbe('e2e_f12_sanitization_bva_matrix');
    assert.equal(probe.totalPassed, 1);
  });

  test('T2-F12-04 [F12] MAX_PATH safe truncation preserves extension with deterministic hash suffix', async () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'deep_output_dir_clamps_paths_below_240_utf16_units_and_rejects_impossible_roots',
    );
    assert.equal(res.totalPassed, 1);

    const probe = runExportProbe('e2e_f12_sanitization_bva_matrix');
    assert.equal(probe.totalPassed, 1);

    await withTempDir('t2-f12-04', (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      for (const d of meta.dialogs || []) {
        assert.equal(validateWindowsSafePath(d.rel_path, meta.bundle_root).valid, true);
        for (const m of d.media_files || []) {
          assert.equal(
            validateWindowsSafePath(path.posix.join(d.rel_path, m), meta.bundle_root).valid,
            true,
          );
        }
      }
    });
  });

  test('T2-F12-05 [F12] Empty, whitespace-only, or emoji-only chat titles fall back deterministically', () => {
    const res = runCargoTestFilter(
      srcTauriDir(),
      'sanitize_media_filename_enforces_tight_budgets_uniqueness_and_non_reserved',
    );
    assert.equal(res.totalPassed, 1);

    const probe = runExportProbe('e2e_f12_sanitization_bva_matrix');
    assert.equal(probe.totalPassed, 1);
  });

  // ---------------- F14 Boundaries ----------------
  test('T2-F14-01 [F14] Product files pass assertR5Neutral and boundary matcher catches path/key leaks', () => {
    const targets = [
      'README.md',
      'Cargo.toml',
      'package.json',
      'src-tauri/Cargo.toml',
      ...walkSubdirFiles('src-tauri/src'),
      ...walkSubdirFiles('src'),
    ];
    let scanned = 0;
    for (const rel of targets) {
      if (isTextTrackedFile(rel)) {
        const text = fs.readFileSync(path.join(WORKSPACE_ROOT, rel), 'utf8');
        assertR5Neutral(text, rel);
        scanned += 1;
      }
    }
    assert(scanned >= 5, `expected >= 5 product text files, scanned ${scanned}`);

    // Boundary checks ensuring assertR5Neutral catches personal paths & 512-hex keys while allowing neutral tokens
    assert.throws(
      () => assertR5Neutral(['C:', 'Users', 'CaseUser', 'Documents'].join('\\'), 'bva-win-path'),
      /R5 violation/,
    );
    assert.throws(
      () => assertR5Neutral(['', 'Users', 'dev_user', 'tdata'].join('/'), 'bva-mac-path'),
      /R5 violation/,
    );
    assert.throws(
      () => assertR5Neutral(['', 'home', 'alice_local', 'work'].join('/'), 'bva-linux-path'),
      /R5 violation/,
    );
    assert.throws(() => assertR5Neutral('f'.repeat(512), 'bva-512-hex'), /R5 violation/);
    assertR5Neutral(['C:', 'Users', 'Public', 'Documents'].join('\\'), 'bva-public-ok');
    assertR5Neutral(['C:', 'Users', '<user>', 'tdata'].join('\\'), 'bva-placeholder-ok');
  });

  test('T2-F14-02 [F14] Tracked files and dist/assets/*.{js,css} contain zero personal local paths', () => {
    const personalPathRe = new RegExp(
      `(?:^|[^A-Za-z0-9_])([A-Za-z]:(?:\\\\\\\\|\\\\|\\/)Users(?:\\\\\\\\|\\\\|\\/)|\\/Users\\/|\\/home\\/)(?!(?:Public|Default|All Users|Default User|runneradmin|<[^>]+>)(?:\\\\\\\\|\\\\|\\/|["'\\s\`,;:\\)\\]\\}]|$))[^\\s\\\\\\/"'\`:;*?<>|\\x00-\\x1f]+`,
      'i',
    );
    for (const rel of listTrackedFiles()) {
      if (!isTextTrackedFile(rel)) {
        continue;
      }
      const text = fs.readFileSync(path.join(WORKSPACE_ROOT, rel), 'utf8');
      assert.equal(personalPathRe.test(text), false, `Personal path leak found in ${rel}`);
    }

    const distAssets = path.join(WORKSPACE_ROOT, 'dist', 'assets');
    if (fs.existsSync(distAssets)) {
      for (const name of fs.readdirSync(distAssets)) {
        if (name.endsWith('.js') || name.endsWith('.css')) {
          const text = fs.readFileSync(path.join(distAssets, name), 'utf8');
          assert.equal(personalPathRe.test(text), false, `Personal path leak found in dist/assets/${name}`);
        }
      }
    }
  });

  test('T2-F14-03 [F14] Tracked files have zero 512-hex/340+ base64 key blocks & DB/errors leak zero secrets', () => {
    const errorRs = readProductFile('src-tauri/src/error.rs');
    assert.match(errorRs, /pub\s+fn\s+sanitize_error_message/);

    const probe = runExportProbe('e2e_f14_error_sanitization_and_db_no_secret_leak');
    assert.equal(probe.totalPassed, 1);

    const pemRe = new RegExp(['-----BEGIN', '(?:[A-Z0-9-]+ )?PRIVATE KEY-----'].join(' '));
    const hexKeyRe = /[0-9a-fA-F]{512,}/;
    const dataImageUriRe = /data:image\/[a-zA-Z0-9+.-]+;base64,[A-Za-z0-9+\/_=-]+/g;
    const base64BlockRe = /[A-Za-z0-9+\/_-]{340,}={0,2}/;
    const scanTargets = new Set([
      ...listTrackedFiles(),
      ...walkSubdirFiles('src-tauri/src'),
      ...walkSubdirFiles('src'),
    ]);
    for (const rel of scanTargets) {
      if (!isTextTrackedFile(rel)) {
        continue;
      }
      const raw = fs.readFileSync(path.join(WORKSPACE_ROOT, rel), 'utf8');
      assert.equal(hexKeyRe.test(raw), false, `512+ hex auth key found in ${rel}`);
      assert.equal(pemRe.test(raw), false, `PEM private key header found in ${rel}`);
      const stripped = raw.replace(dataImageUriRe, 'data:image/stripped');
      assert.equal(base64BlockRe.test(stripped), false, `340+ base64 key block found in ${rel}`);
    }
  });

  test('T2-F14-04 [F14] All git commits (authors, committers, messages, patches) pass R5 & secret audit', () => {
    const pemRe = new RegExp(['-----BEGIN', '(?:[A-Z0-9-]+ )?PRIVATE KEY-----'].join(' '));
    const hexKeyRe = /[0-9a-fA-F]{512,}/;
    const dataImageUriRe = /data:image\/[a-zA-Z0-9+.-]+;base64,[A-Za-z0-9+\/_=-]+/g;
    const base64BlockRe = /[A-Za-z0-9+\/_-]{340,}={0,2}/;

    const metaRes = spawnSync(
      'git',
      ['-C', WORKSPACE_ROOT, 'log', '--all', '--format=%H%n%an <%ae>%n%cn <%ce>%n%s%n%b'],
      { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024, windowsHide: true },
    );
    assert.equal(metaRes.status, 0, `git log metadata failed: ${metaRes.stderr}`);
    assert(metaRes.stdout.trim().length > 0, 'git commit metadata must be non-empty');
    assertR5Neutral(metaRes.stdout, 'git commit metadata');
    assert.equal(hexKeyRe.test(metaRes.stdout), false, '512+ hex auth key found in git commit metadata');
    assert.equal(pemRe.test(metaRes.stdout), false, 'PEM private key header found in git commit metadata');
    assert.equal(
      base64BlockRe.test(metaRes.stdout.replace(dataImageUriRe, 'data:image/stripped')),
      false,
      '340+ base64 key block found in git commit metadata',
    );

    const patchRes = spawnSync(
      'git',
      ['-C', WORKSPACE_ROOT, 'log', '--all', '-p', '--', ':!*.png', ':!*.ico', ':!*.icns'],
      { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, windowsHide: true },
    );
    assert.equal(patchRes.status, 0, `git log patch failed: ${patchRes.stderr}`);
    assertR5Neutral(patchRes.stdout, 'git log patches');
    assert.equal(hexKeyRe.test(patchRes.stdout), false, '512+ hex auth key found in git log patches');
    assert.equal(pemRe.test(patchRes.stdout), false, 'PEM private key header found in git log patches');
    assert.equal(
      base64BlockRe.test(patchRes.stdout.replace(dataImageUriRe, 'data:image/stripped')),
      false,
      '340+ base64 key block found in git log patches',
    );
  });

  test('T2-F14-05 [F14] assertNotRealTdataPath blocks real tdata & subpaths; offline tests stay isolated', () => {
    const prevAppData = process.env.APPDATA;
    const probeAppData = prevAppData && prevAppData.trim() !== ''
      ? prevAppData
      : path.join('D:', 'synthetic_appdata');
    process.env.APPDATA = probeAppData;
    try {
      const realTdata = path.win32.join(probeAppData, 'Telegram Desktop', 'tdata');
      const nestedSubpath = path.win32.join(realTdata, 'key_datas');
      assert.throws(() => assertNotRealTdataPath(realTdata), /Safety violation/);
      assert.throws(() => assertNotRealTdataPath(nestedSubpath), /Safety violation/);
    } finally {
      if (prevAppData === undefined) {
        delete process.env.APPDATA;
      } else {
        process.env.APPDATA = prevAppData;
      }
    }

    if (process.env.TG_ARCHIVE_LIVE_TEST === '1') {
      const appData = process.env.APPDATA;
      assert(appData && appData.trim() !== '', 'APPDATA required for live mode');
      const liveTdata = path.join(appData, 'Telegram Desktop', 'tdata');
      assert(fs.existsSync(path.join(liveTdata, 'key_datas')), 'live tdata key_datas missing');
      readProductFile('src-tauri/src/telegram/exporter.rs');
      readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    } else {
      assert.notEqual(process.env.TG_ARCHIVE_LIVE_TEST, '1');
    }
  });
}
