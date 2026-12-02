import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import {
  ARTIFACTS_DIR,
  TESTS_DIR,
  WORKSPACE_ROOT,
  assertNotRealTdataPath,
  assertR5Neutral,
  cleanupArtifactsIfEmpty,
  withTempDir,
} from '../helpers/fixtures.mjs';
import {
  isPidAlive,
  runBundleProbe,
  runCargoTestFilter,
  spawnDummyProcess,
} from '../helpers/proc_proxy.mjs';
import {
  assertNoSecretFields,
  validateChatMarkdown,
  validateExportTaskRequest,
  validateManifestJson,
  validateMessagesJsonl,
  validateSummaryJson,
  validateWindowsSafePath,
} from '../helpers/schema_validator.mjs';

export const SUITE_CASES = Object.freeze([
  // F9: Batch Export (Takeout + GetHistory + Watermarks)
  { id: 'T1-F9-01', tier: 1, feature: 'F9', description: 'start_export_task IPC & exporter group targets by client_id under ClientSessionLease' },
  { id: 'T1-F9-02', tier: 1, feature: 'F9', description: 'exporter uses InitTakeoutSession + InvokeWithTakeout + FinishTakeoutSession and passes cargo test exporter' },
  { id: 'T1-F9-03', tier: 1, feature: 'F9', description: 'exporter falls back to GetHistory when Takeout is unavailable and passes cargo test exporter' },
  { id: 'T1-F9-04', tier: 1, feature: 'F9', description: 'exporter enforces incremental watermarks (get_watermark/upsert_watermark) and date cutoffs' },
  { id: 'T1-F9-05', tier: 1, feature: 'F9', description: 'exporter resolves speakers (users/chats) and reply context snippets and passes cargo test exporter' },

  // F10: Generic Media Filtering, Size Limits & Downloads
  { id: 'T1-F10-01', tier: 1, feature: 'F10', description: 'exporter handles all 5 MediaPolicy variants and aligns with MediaPolicy contract' },
  { id: 'T1-F10-02', tier: 1, feature: 'F10', description: 'exporter enforces max_file_size_mb byte cutoff prior to downloading media' },
  { id: 'T1-F10-03', tier: 1, feature: 'F10', description: 'exporter uses bounded concurrency for media downloads and passes cargo test exporter' },
  { id: 'T1-F10-04', tier: 1, feature: 'F10', description: 'exporter skips existing media files without re-downloading' },
  { id: 'T1-F10-05', tier: 1, feature: 'F10', description: 'exporter emits ExportProgressEvent with exported_media counts aligned with src/types/ipc.ts' },

  // F11: Instant Cancellation & <3s Client Relaunch
  { id: 'T1-F11-01', tier: 1, feature: 'F11', description: 'state.rs holds CancellationToken and commands.rs exposes cancel_active_task' },
  { id: 'T1-F11-02', tier: 1, feature: 'F11', description: 'exporter checks CancellationToken in both RPC message loop and media download tasks' },
  { id: 'T1-F11-03', tier: 1, feature: 'F11', description: 'exporter wraps client quit() in bounded tokio::time::timeout' },
  { id: 'T1-F11-04', tier: 1, feature: 'F11', description: 'cancellation emits Cancelling, persists cancelled ExportRunSummary, and exposes get_export_history' },
  { id: 'T1-F11-05', tier: 1, feature: 'F11', description: 'cancellation drops ClientSessionLease, emits ClientRestored, and relaunches within < 3 seconds' },

  // F12: AI-Agent Structured Bundle & Path Sanitization
  { id: 'T1-F12-01', tier: 1, feature: 'F12', description: 'formatter/agent_bundle.rs emits schema-valid R5-neutral summary.json' },
  { id: 'T1-F12-02', tier: 1, feature: 'F12', description: 'formatter/agent_bundle.rs emits <account>_<uid>/<chat>_<pid>/manifest.json' },
  { id: 'T1-F12-03', tier: 1, feature: 'F12', description: 'formatter/agent_bundle.rs formats chat.md with timezone_offset_minutes & R5-neutral templates' },
  { id: 'T1-F12-04', tier: 1, feature: 'F12', description: 'formatter/agent_bundle.rs writes line-delimited messages.jsonl with speaker/reply/media fields' },
  { id: 'T1-F12-05', tier: 1, feature: 'F12', description: 'formatter/agent_bundle.rs sanitizes media/ & chat directory paths for Windows safety' },

  // F14: E2E Pass, Live Read-Only Test, Cleanup & Hygiene
  { id: 'T1-F14-01', tier: 1, feature: 'F14', description: 'zero hardcoded auth keys/secrets/passcodes in repo and sanitize_error_message redacts credentials' },
  { id: 'T1-F14-02', tier: 1, feature: 'F14', description: 'all non-binary tracked files pass assertR5Neutral de-identification check' },
  { id: 'T1-F14-03', tier: 1, feature: 'F14', description: 'git log --all -p passes assertR5Neutral across commit messages and patches' },
  { id: 'T1-F14-04', tier: 1, feature: 'F14', description: 'TG_ARCHIVE_LIVE_TEST=1 safety gate isolates real %APPDATA%\\Telegram Desktop\\tdata' },
  { id: 'T1-F14-05', tier: 1, feature: 'F14', description: '.gitignore & workspace hygiene check confirms zero leaked exports/*.db/stale temp dirs' },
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
  // ---------------- F9: Batch Export (Takeout + GetHistory + Watermarks) ----------------
  test('T1-F9-01 [F9] start_export_task IPC & exporter group targets by client_id under ClientSessionLease', () => {
    const probe = runExportProbe('e2e_f9_export_task_request_and_progress_events_contract');
    assert.equal(probe.totalPassed, 1);

    validateExportTaskRequest({
      targets: [{ account_id: 'acc_1001', peer_id: 1000001 }],
      start_ts: 1764000000,
      end_ts: 1764547200,
      incremental: true,
      media_policy: 'documents_and_images',
      max_file_size_mb: 50,
      export_markdown: true,
      export_jsonl: true,
      output_dir: 'D:\\synthetic\\exports\\run_01',
      timezone_offset_minutes: 480,
      force_close_running: false,
    });

    const libRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/lib.rs'));
    assert.match(libRs, /pub\s+mod\s+telegram\s*;/);

    const commandsRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/commands.rs'));
    assert.match(commandsRs, /pub\s+async\s+fn\s+start_export_task/);
    assert.match(commandsRs, /\bChannel\s*<[^>]*ExportProgressEvent\s*>/);

    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /client_id/);
    assert.match(exporterRs, /ClientSessionLease|acquire_lease|with_client_lease|acquire\s*\(|process_guard/);
  });

  test('T1-F9-02 [F9] exporter uses InitTakeoutSession + InvokeWithTakeout + FinishTakeoutSession', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /InitTakeoutSession/);
    assert.match(exporterRs, /InvokeWithTakeout/);
    assert.match(exporterRs, /FinishTakeoutSession/);

    const targeted = runCargoTestFilter(
      srcTauriDir(),
      'takeout_fallback_pagination_watermark_speakers_and_reply_snippets',
    );
    assert.equal(targeted.totalPassed, 1);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T1-F9-03 [F9] exporter falls back to GetHistory when Takeout fails or is unavailable', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /GetHistory/);
    assert.match(exporterRs, /InitTakeoutSession/);

    const targeted = runCargoTestFilter(
      srcTauriDir(),
      'takeout_fallback_pagination_watermark_speakers_and_reply_snippets',
    );
    assert.equal(targeted.totalPassed, 1);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T1-F9-04 [F9] exporter enforces incremental watermarks and date range cutoffs', () => {
    const probe = runExportProbe('e2e_f9_export_watermark_monotonic_and_persistence');
    assert.equal(probe.totalPassed, 1);

    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /get_watermark/);
    assert.match(exporterRs, /upsert_watermark/);
    assert.match(exporterRs, /incremental/);
    assert.match(exporterRs, /last_exported_msg_id/);
    assert.match(exporterRs, /start_ts/);
    assert.match(exporterRs, /end_ts/);

    const targeted = runCargoTestFilter(
      srcTauriDir(),
      'takeout_fallback_pagination_watermark_speakers_and_reply_snippets',
    );
    assert.equal(targeted.totalPassed, 1);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T1-F9-05 [F9] exporter resolves speakers (users/chats) and reply context snippets', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(
      exporterRs,
      /(?:\busers\b[\s\S]*\bchats\b|\bchats\b[\s\S]*\busers\b|sender|author|resolve_speaker|display_name)/,
    );
    assert.match(exporterRs, /reply_to|reply/);

    const targeted = runCargoTestFilter(
      srcTauriDir(),
      'takeout_fallback_pagination_watermark_speakers_and_reply_snippets',
    );
    assert.equal(targeted.totalPassed, 1);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  // ---------------- F10: Generic Media Filtering, Size Limits & Downloads ----------------
  test('T1-F10-01 [F10] exporter implements all 5 MediaPolicy variants', () => {
    const probe = runExportProbe('e2e_f10_media_policy_and_run_summary_contract');
    assert.equal(probe.totalPassed, 1);
    const mediaProbe = runExportProbe('e2e_f10_should_download_media_and_target_dedup');
    assert.equal(mediaProbe.totalPassed, 1);

    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    for (const variant of ['All', 'DocumentsAndImages', 'ImagesOnly', 'DocumentsOnly', 'MetadataOnly']) {
      assert.match(exporterRs, new RegExp(`MediaPolicy::${variant}\\b|\\b${variant}\\b`));
    }

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T1-F10-02 [F10] exporter converts max_file_size_mb to bytes and filters before download', () => {
    const mediaProbe = runExportProbe('e2e_f10_should_download_media_and_target_dedup');
    assert.equal(mediaProbe.totalPassed, 1);

    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /max_file_size_mb/);
    assert.match(exporterRs, /(?:1024(?:_?u64)?\s*\*\s*1024(?:_?u64)?|1_048_576(?:_?u64)?|1048576(?:_?u64)?|1(?:_?u64)?\s*<<\s*20)/);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T1-F10-03 [F10] exporter downloads media using bounded concurrency', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /Semaphore|JoinSet|buffer_unordered/);
    assert.match(exporterRs, /download_media|GetFile/);

    const targeted = runCargoTestFilter(
      srcTauriDir(),
      'download_media_concurrency_skip_existing_error_isolation_and_cancel_cleanup',
    );
    assert.equal(targeted.totalPassed, 1);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T1-F10-04 [F10] exporter skips existing media files without re-downloading', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /(?:\.exists\s*\(|try_exists\s*\(|metadata\s*\()/);

    const targeted = runCargoTestFilter(
      srcTauriDir(),
      'download_media_concurrency_skip_existing_error_isolation_and_cancel_cleanup',
    );
    assert.equal(targeted.totalPassed, 1);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T1-F10-05 [F10] exporter emits ExportProgressEvent with media counts aligned with src/types/ipc.ts', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    for (const ev of ['RunStarted', 'DialogStarted', 'DialogProgress', 'DialogCompleted', 'RunFinished']) {
      assert.match(exporterRs, new RegExp(`\\b${ev}\\b`));
    }
    assert.match(exporterRs, /exported_media/);

    const ipcTs = readProductFile('src/types/ipc.ts');
    assert.match(ipcTs, /ExportProgressEvent/);
    assert.match(ipcTs, /exported_media/);
    assert.match(ipcTs, /documents_and_images/);
  });

  // ---------------- F11: Instant Cancellation & <3s Client Relaunch ----------------
  test('T1-F11-01 [F11] state.rs holds CancellationToken and commands.rs exposes cancel_active_task', () => {
    const cargo = readProductFile('src-tauri/Cargo.toml');
    assert.match(cargo, /tokio-util\s*=.*rt/);

    const stateRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/state.rs'));
    assert.match(stateRs, /CancellationToken/);

    const commandsRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/commands.rs'));
    assert.match(commandsRs, /pub\s+async\s+fn\s+cancel_active_task/);
    assert.match(`${stateRs}\n${commandsRs}`, /\.cancel\s*\(/);
  });

  test('T1-F11-02 [F11] exporter checks CancellationToken in RPC and media download loops', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /CancellationToken/);
    assert.match(exporterRs, /tokio::select!|is_cancelled\s*\(|cancelled\s*\(/);

    const res = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(res.totalPassed >= 1);
  });

  test('T1-F11-03 [F11] exporter wraps client quit() in bounded tokio::time::timeout', () => {
    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /shutdown_within\s*\(/);
    assert.match(exporterRs, /CANCEL_SHUTDOWN_TIMEOUT|DEFAULT_SHUTDOWN_TIMEOUT/);

    const clientFactoryRs = stripRustCommentsAndTests(
      readProductFile('src-tauri/src/telegram/client_factory.rs'),
    );
    assert.match(clientFactoryRs, /pub\s+async\s+fn\s+shutdown_within/);
    assert.match(clientFactoryRs, /\btimeout\s*\(|tokio::time::timeout|time::timeout/);
    assert.match(clientFactoryRs, /quit\s*\(/);
    assert.match(clientFactoryRs, /\.abort\s*\(/);

    const slaRes = runCargoTestFilter(
      srcTauriDir(),
      'bounded_shutdown_aborts_stalled_runner_under_3s_sla',
    );
    assert.equal(slaRes.totalPassed, 1);

    const probe = runExportProbe('e2e_f11_stalled_session_shutdown_within_under_3s');
    assert.equal(probe.totalPassed, 1);
  });

  test('T1-F11-04 [F11] cancellation emits Cancelling, persists cancelled summary, and exposes get_export_history', () => {
    const probe = runExportProbe('e2e_f11_cancelled_error_and_partial_run_persistence');
    assert.equal(probe.totalPassed, 1);

    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /Cancelling/);
    assert.match(exporterRs, /cancelled/);
    assert.match(exporterRs, /insert_export_run/);

    const commandsRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/commands.rs'));
    assert.match(commandsRs, /pub\s+async\s+fn\s+get_export_history/);
  });

  test('T1-F11-05 [F11] cancellation drops ClientSessionLease, emits ClientRestored, and relaunches < 3s', async () => {
    const guardRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/discovery/process_guard.rs'));
    assert.match(guardRs, /ClientSessionLease/);
    assert.match(guardRs, /impl\s+Drop\s+for\s+ClientSessionLease/);

    const exporterRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/telegram/exporter.rs'));
    assert.match(exporterRs, /ClientRestored/);

    const expRes = runCargoTestFilter(srcTauriDir(), 'exporter');
    assert(expRes.totalPassed >= 1);
    const guardRes = runCargoTestFilter(srcTauriDir(), 'process_guard');
    assert(guardRes.totalPassed >= 1);

    const cancelProbe = runExportProbe('e2e_f11_process_guard_cancel_during_drain_relaunches_under_3s');
    assert.equal(cancelProbe.totalPassed, 1);

    // Measure controlled abort + relaunch latency SLA (< 3000 ms)
    const procA = await spawnDummyProcess({ args: ['-workdir', 'cancel_sla_probe'] });
    let procB = null;
    try {
      const t0 = performance.now();
      const exitRes = await procA.requestGracefulExit(1500);
      assert.equal(exitRes.exited, true);
      procB = await spawnDummyProcess({ args: ['-workdir', 'cancel_sla_probe'] });
      const elapsedMs = performance.now() - t0;
      assert.equal(isPidAlive(procB.pid), true);
      assert(elapsedMs < 3000, `Cancel + relaunch took ${elapsedMs.toFixed(1)} ms (>= 3000 ms)`);
    } finally {
      await procA.forceKill();
      if (procB) {
        await procB.forceKill();
      }
    }
  });

  // ---------------- F12: AI-Agent Structured Bundle & Path Sanitization ----------------
  test('T1-F12-01 [F12] formatter/agent_bundle.rs emits schema-valid R5-neutral summary.json', async () => {
    const probe = runExportProbe('e2e_f12_export_run_summary_serialization_and_timezone_contract');
    assert.equal(probe.totalPassed, 1);
    const writerProbe = runExportProbe('e2e_f12_real_bundle_writer_and_windows_path_sanitization');
    assert.equal(writerProbe.totalPassed, 1);

    const libRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/lib.rs'));
    assert.match(libRs, /pub\s+mod\s+formatter\s*;/);

    const modRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/formatter/mod.rs'));
    assert.match(modRs, /pub\s+mod\s+agent_bundle\s*;/);

    const bundleRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/formatter/agent_bundle.rs'));
    assert.match(bundleRs, /summary\.json/);

    const res = runCargoTestFilter(srcTauriDir(), 'formatter');
    assert(res.totalPassed >= 1);

    await withTempDir('t1-f12-01', async (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      assert(fs.existsSync(meta.summary_path), 'summary.json must be written to disk');
      const summary = JSON.parse(fs.readFileSync(meta.summary_path, 'utf8'));
      validateSummaryJson(summary);
      assert.equal(summary.dialogs.length, 2);
      assert.equal(summary.totals.exported_dialogs, 2);
    });
  });

  test('T1-F12-02 [F12] formatter/agent_bundle.rs emits <account>_<uid>/<chat>_<pid>/manifest.json', async () => {
    const bundleRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/formatter/agent_bundle.rs'));
    assert.match(bundleRs, /manifest\.json/);
    assert.match(bundleRs, /watermark_before_msg_id/);
    assert.match(bundleRs, /watermark_after_msg_id/);

    const res = runCargoTestFilter(srcTauriDir(), 'formatter');
    assert(res.totalPassed >= 1);

    await withTempDir('t1-f12-02', async (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      assert.equal(meta.dialogs.length, 2);
      for (const d of meta.dialogs) {
        assert(fs.existsSync(d.manifest_path), `manifest.json missing at ${d.manifest_path}`);
        const manifest = JSON.parse(fs.readFileSync(d.manifest_path, 'utf8'));
        validateManifestJson(manifest);
      }
      const firstManifest = JSON.parse(fs.readFileSync(meta.dialogs[0].manifest_path, 'utf8'));
      assert.equal(firstManifest.stats.watermark_before_msg_id, 90);
      assert.equal(firstManifest.stats.watermark_after_msg_id, 103);
    });
  });

  test('T1-F12-03 [F12] formatter/agent_bundle.rs formats chat.md with timezone offset & R5-neutral copy', async () => {
    const rawBundle = readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    assertR5Neutral(rawBundle, 'src-tauri/src/formatter/agent_bundle.rs');

    const bundleRs = stripRustCommentsAndTests(rawBundle);
    assert.match(bundleRs, /chat\.md/);
    assert.match(bundleRs, /timezone_offset_minutes|tz_offset|FixedOffset|chrono/);

    const res = runCargoTestFilter(srcTauriDir(), 'formatter');
    assert(res.totalPassed >= 1);

    await withTempDir('t1-f12-03', async (dir) => {
      const meta = runBundleProbe(dir, ['--tz-offset', '-300']);
      for (const d of meta.dialogs) {
        assert(fs.existsSync(d.markdown_path), `chat.md missing at ${d.markdown_path}`);
        const md = fs.readFileSync(d.markdown_path, 'utf8');
        validateChatMarkdown(md);
        assert(md.includes('UTC-05:00'), 'chat.md must reflect negative timezone offset UTC-05:00');
      }
    });
  });

  test('T1-F12-04 [F12] formatter/agent_bundle.rs writes line-delimited messages.jsonl with neutral schema', async () => {
    const rawBundle = readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    assertR5Neutral(rawBundle, 'src-tauri/src/formatter/agent_bundle.rs');

    const bundleRs = stripRustCommentsAndTests(rawBundle);
    assert.match(bundleRs, /messages\.jsonl/);
    assert.match(bundleRs, /msg_id/);

    const res = runCargoTestFilter(srcTauriDir(), 'formatter');
    assert(res.totalPassed >= 1);

    await withTempDir('t1-f12-04', async (dir) => {
      const meta = runBundleProbe(dir, []);
      for (const d of meta.dialogs) {
        assert(fs.existsSync(d.jsonl_path), `messages.jsonl missing at ${d.jsonl_path}`);
        const jsonl = fs.readFileSync(d.jsonl_path, 'utf8');
        validateMessagesJsonl(jsonl);
      }
    });
  });

  test('T1-F12-05 [F12] formatter/agent_bundle.rs sanitizes media/ and chat directories for Windows safety', async () => {
    const bundleRs = stripRustCommentsAndTests(readProductFile('src-tauri/src/formatter/agent_bundle.rs'));
    assert.match(bundleRs, /media/);
    assert.match(bundleRs, /sanitize/i);

    const res = runCargoTestFilter(srcTauriDir(), 'formatter');
    assert(res.totalPassed >= 1);

    const writerProbe = runExportProbe('e2e_f12_real_bundle_writer_and_windows_path_sanitization');
    assert.equal(writerProbe.totalPassed, 1);

    await withTempDir('t1-f12-05', async (dir) => {
      const meta = runBundleProbe(dir, ['--reserved-title']);
      for (const d of meta.dialogs) {
        assert.equal(
          validateWindowsSafePath(d.rel_path, meta.bundle_root).valid,
          true,
          `Dialog rel_path must be Windows-safe: ${d.rel_path}`,
        );
        for (const relFile of ['manifest.json', 'chat.md', 'messages.jsonl']) {
          const check = validateWindowsSafePath(`${d.rel_path}/${relFile}`, meta.bundle_root);
          assert.equal(check.valid, true, `Bundle file path unsafe: ${d.rel_path}/${relFile} (${check.reason})`);
        }
        for (const m of d.media_files) {
          const mediaRel = `${d.rel_path}/${m}`;
          const check = validateWindowsSafePath(mediaRel, meta.bundle_root);
          assert.equal(check.valid, true, `Media path unsafe: ${mediaRel} (${check.reason})`);
          assert.equal(
            fs.existsSync(path.join(meta.bundle_root, d.rel_path, m)),
            true,
            `Media file missing on disk: ${mediaRel}`,
          );
        }
      }
    });
  });

  // ---------------- F14: E2E Pass, Live Read-Only Test, Cleanup & Hygiene ----------------
  test('T1-F14-01 [F14] zero hardcoded auth keys/secrets/passcodes in repo and sanitize_error_message works', () => {
    const probe = runExportProbe('e2e_f14_error_sanitization_and_db_no_secret_leak');
    assert.equal(probe.totalPassed, 1);

    const pemRe = new RegExp(['-----BEGIN', '(?:[A-Z0-9-]+ )?PRIVATE KEY-----'].join(' '));
    const hexKeyRe = /[0-9a-fA-F]{512,}/;
    const dataImageUriRe = /data:image\/[a-zA-Z0-9+.-]+;base64,[A-Za-z0-9+\/_=-]+/g;
    const base64BlockRe = /[A-Za-z0-9+\/_-]{340,}={0,2}/;
    const tracked = listTrackedFiles();
    assert(tracked.length > 0, 'git ls-files must return tracked files');

    const scanTargets = new Set([
      ...tracked,
      ...walkSubdirFiles('src-tauri/src'),
      ...walkSubdirFiles('src'),
    ]);
    for (const rel of scanTargets) {
      if (!isTextTrackedFile(rel)) {
        continue;
      }
      const raw = fs.readFileSync(path.join(WORKSPACE_ROOT, rel), 'utf8');
      assert(!hexKeyRe.test(raw), `512+ hex auth key pattern found in ${rel}`);
      assert(!pemRe.test(raw), `PEM private key header found in ${rel}`);
      const stripped = raw.replace(dataImageUriRe, 'data:image/stripped');
      assert(!base64BlockRe.test(stripped), `340+ base64 key block found in ${rel}`);
    }

    assertNoSecretFields({ id: 'c1', passcode_locked: true, passcode_unlocked: false }, 'client');
  });

  test('T1-F14-02 [F14] all non-binary tracked files pass assertR5Neutral de-identification check', () => {
    const tracked = listTrackedFiles();
    let scanned = 0;
    for (const rel of tracked) {
      if (!isTextTrackedFile(rel)) {
        continue;
      }
      const text = fs.readFileSync(path.join(WORKSPACE_ROOT, rel), 'utf8');
      assertR5Neutral(text, rel);
      scanned += 1;
    }
    assert(scanned >= 10, `expected >= 10 tracked text files, scanned ${scanned}`);
  });

  test('T1-F14-03 [F14] git log --all -p passes assertR5Neutral across commit messages and patches', () => {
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
    assert(!hexKeyRe.test(metaRes.stdout), '512+ hex auth key found in git commit metadata');
    assert(!pemRe.test(metaRes.stdout), 'PEM private key header found in git commit metadata');
    assert(
      !base64BlockRe.test(metaRes.stdout.replace(dataImageUriRe, 'data:image/stripped')),
      '340+ base64 key block found in git commit metadata',
    );

    const gitRes = spawnSync(
      'git',
      ['-C', WORKSPACE_ROOT, 'log', '--all', '-p', '--', ':!*.png', ':!*.ico', ':!*.icns'],
      { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, windowsHide: true },
    );
    assert.equal(gitRes.status, 0, `git log failed: ${gitRes.stderr}`);
    assert(gitRes.stdout.length > 0, 'git log --all -p output must be non-empty');
    assertR5Neutral(gitRes.stdout, 'git log --all -p');
    assert(!hexKeyRe.test(gitRes.stdout), '512+ hex auth key found in git log --all -p');
    assert(!pemRe.test(gitRes.stdout), 'PEM private key header found in git log --all -p');
    assert(
      !base64BlockRe.test(gitRes.stdout.replace(dataImageUriRe, 'data:image/stripped')),
      '340+ base64 key block found in git log --all -p',
    );
  });

  test('T1-F14-04 [F14] TG_ARCHIVE_LIVE_TEST=1 safety gate isolates real %APPDATA%\\Telegram Desktop\\tdata', () => {
    const prevAppData = process.env.APPDATA;
    const probeAppData = prevAppData && prevAppData.trim() !== ''
      ? prevAppData
      : path.join('D:', 'synthetic_appdata');
    process.env.APPDATA = probeAppData;
    try {
      const realTdata = path.win32.join(probeAppData, 'Telegram Desktop', 'tdata');
      assert.throws(() => assertNotRealTdataPath(realTdata), /Safety violation/);
    } finally {
      if (prevAppData === undefined) {
        delete process.env.APPDATA;
      } else {
        process.env.APPDATA = prevAppData;
      }
    }

    for (const suiteName of [
      'tier1_core_contracts.test.mjs',
      'tier2_core_boundaries.test.mjs',
      'tier1_export_hygiene.test.mjs',
      'tier2_export_hygiene_bva.test.mjs',
    ]) {
      const suitePath = path.join(TESTS_DIR, 'suites', suiteName);
      if (fs.existsSync(suitePath)) {
        const src = fs.readFileSync(suitePath, 'utf8');
        assert.doesNotMatch(
          src,
          /TG_ARCHIVE_LIVE_TEST\s*=\s*['"]1['"]/,
          `${suiteName} must never hardcode TG_ARCHIVE_LIVE_TEST=1`,
        );
      }
    }

    if (process.env.TG_ARCHIVE_LIVE_TEST === '1') {
      const appData = process.env.APPDATA;
      assert(appData && appData.trim() !== '', 'APPDATA required when TG_ARCHIVE_LIVE_TEST=1');
      const keyDatas = path.join(appData, 'Telegram Desktop', 'tdata', 'key_datas');
      assert(fs.existsSync(keyDatas), `Live tdata key_datas not found at ${keyDatas}`);
      readProductFile('src-tauri/src/telegram/exporter.rs');
      readProductFile('src-tauri/src/formatter/agent_bundle.rs');
    }
  });

  test('T1-F14-05 [F14] .gitignore & workspace hygiene check confirms zero leaked exports/*.db/stale temp dirs', async () => {
    const gitignore = readProductFile('.gitignore');
    for (const pattern of ['exports/', '*.db', '*.db-shm', '*.db-wal', '*.log', 'dist/', 'src-tauri/target/']) {
      assert(gitignore.includes(pattern), `.gitignore must include ${pattern}`);
    }

    assert.equal(
      fs.existsSync(path.join(WORKSPACE_ROOT, 'exports')),
      false,
      'workspace root must not contain leftover exports/ directory',
    );
    for (const dirToCheck of [WORKSPACE_ROOT, path.join(WORKSPACE_ROOT, 'src-tauri')]) {
      for (const entry of fs.readdirSync(dirToCheck, { withFileTypes: true })) {
        if (
          entry.name.endsWith('.db') ||
          entry.name.endsWith('.db-shm') ||
          entry.name.endsWith('.db-wal') ||
          entry.name.startsWith('live_test_')
        ) {
          assert.fail(`Leaked runtime artifact found in ${dirToCheck}: ${entry.name}`);
        }
      }
    }

    let createdDir = null;
    await withTempDir('f14-hygiene', async (dir) => {
      createdDir = dir;
      fs.writeFileSync(path.join(dir, 'sample.txt'), 'ok', 'utf8');
    });
    assert.equal(fs.existsSync(createdDir), false, 'withTempDir must clean up temp dir');
    cleanupArtifactsIfEmpty();

    if (fs.existsSync(ARTIFACTS_DIR)) {
      for (const entry of fs.readdirSync(ARTIFACTS_DIR, { withFileTypes: true })) {
        if (!entry.isDirectory()) {
          continue;
        }
        const m = /^(?:tmp|rust|rust-export)-.+-(\d+)-(?:[0-9a-f]+|\d+)$/i.exec(entry.name);
        if (m) {
          const ownerPid = Number.parseInt(m[1], 10);
          if (ownerPid === process.pid || !isPidAlive(ownerPid)) {
            assert.fail(`Stale leaked temp artifact directory found: ${entry.name}`);
          }
        }
      }
    }
  });
}
