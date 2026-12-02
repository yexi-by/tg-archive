import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { run as runNodeTests } from 'node:test';
import { spec as specReporter } from 'node:test/reporters';
import { pathToFileURL, fileURLToPath } from 'node:url';
import { launchBrowserSession } from './helpers/browser.mjs';
import {
  CHAT_TYPES,
  TESTS_DIR,
  WORKSPACE_ROOT,
  assertR5Neutral,
  cleanupArtifactsIfEmpty,
  createSyntheticAppDb,
  generateSyntheticDialogs,
  querySyntheticAppDb,
  withTempDir,
} from './helpers/fixtures.mjs';
import {
  connectViaHttpConnect,
  connectViaSocks5,
  isPidAlive,
  spawnDummyProcess,
  startEchoServer,
  startHttpConnectProxy,
  startSocks5Proxy,
} from './helpers/proc_proxy.mjs';
import {
  validateChatMarkdown,
  validateClientWithAccounts,
  validateDialogItem,
  validateExportRunSummary,
  validateManifestJson,
  validateMessagesJsonl,
  validateSummaryJson,
  validateWindowsSafePath,
} from './helpers/schema_validator.mjs';
import { injectTauriMock } from './helpers/tauri_mock.mjs';

export const SUITE_REGISTRY = Object.freeze([
  {
    id: 'tier1_core_contracts',
    tier: 1,
    features: ['F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8'],
    expectedCount: 40,
    file: 'suites/tier1_core_contracts.test.mjs',
  },
  {
    id: 'tier1_export_hygiene',
    tier: 1,
    features: ['F9', 'F10', 'F11', 'F12', 'F14'],
    expectedCount: 25,
    file: 'suites/tier1_export_hygiene.test.mjs',
  },
  {
    id: 'tier1_ui',
    tier: 1,
    features: ['F13'],
    expectedCount: 5,
    file: 'suites/tier1_ui.test.mjs',
  },
  {
    id: 'tier2_core_boundaries',
    tier: 2,
    features: ['F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8'],
    expectedCount: 40,
    file: 'suites/tier2_core_boundaries.test.mjs',
  },
  {
    id: 'tier2_export_hygiene_bva',
    tier: 2,
    features: ['F9', 'F10', 'F11', 'F12', 'F14'],
    expectedCount: 25,
    file: 'suites/tier2_export_hygiene_bva.test.mjs',
  },
  {
    id: 'tier2_ui_bva',
    tier: 2,
    features: ['F13'],
    expectedCount: 5,
    file: 'suites/tier2_ui_bva.test.mjs',
  },
  {
    id: 'tier3_pairwise_combos',
    tier: 3,
    features: ['F1-F14'],
    expectedCount: 16,
    file: 'suites/tier3_pairwise_combos.test.mjs',
  },
  {
    id: 'tier4_scenarios',
    tier: 4,
    features: ['F1-F14'],
    expectedCount: 8,
    file: 'suites/tier4_scenarios.test.mjs',
  },
]);

function printUsage(stream = process.stdout) {
  stream.write(
    [
      'tg-archive E2E Test Runner',
      '',
      'Usage:',
      '  node tests/run_e2e.mjs [options]',
      '',
      'Options:',
      '  --tier <1|2|3|4|all>   Select test tier (default: all)',
      '  --suite <id>           Filter by suite ID (repeatable or comma-separated)',
      '  --filter <pattern>     Regex filter for case IDs / descriptions',
      '  --list                 List all registered suites and cases (no execution)',
      '  --json                 Emit JSON output (with --list)',
      '  --self-check           Verify harness helpers independently of product code',
      '  --help, -h             Show this help',
      '',
    ].join('\n'),
  );
}

function parseArgs(argv) {
  const opts = {
    tier: 'all',
    suites: [],
    filter: null,
    list: false,
    json: false,
    selfCheck: false,
    help: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (arg === '--list') {
      opts.list = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '--self-check') {
      opts.selfCheck = true;
    } else if (arg === '--tier') {
      const val = argv[++i];
      if (!val || !['1', '2', '3', '4', 'all'].includes(val)) {
        throw new Error(`Invalid --tier value: ${val ?? '(missing)'}`);
      }
      opts.tier = val;
    } else if (arg.startsWith('--tier=')) {
      const val = arg.slice('--tier='.length);
      if (!['1', '2', '3', '4', 'all'].includes(val)) {
        throw new Error(`Invalid --tier value: ${val}`);
      }
      opts.tier = val;
    } else if (arg === '--suite') {
      const val = argv[++i];
      if (!val) {
        throw new Error('Missing value for --suite');
      }
      for (const s of val.split(',').map((x) => x.trim()).filter(Boolean)) {
        opts.suites.push(s);
      }
    } else if (arg.startsWith('--suite=')) {
      const val = arg.slice('--suite='.length);
      for (const s of val.split(',').map((x) => x.trim()).filter(Boolean)) {
        opts.suites.push(s);
      }
    } else if (arg === '--filter') {
      const val = argv[++i];
      if (!val) {
        throw new Error('Missing value for --filter');
      }
      opts.filter = val;
    } else if (arg.startsWith('--filter=')) {
      opts.filter = arg.slice('--filter='.length);
    } else {
      throw new Error(`Unknown CLI flag: ${arg}`);
    }
  }

  return opts;
}

function selectRegistryEntries(opts) {
  let entries = [...SUITE_REGISTRY];
  if (opts.tier !== 'all') {
    const t = Number.parseInt(opts.tier, 10);
    entries = entries.filter((s) => s.tier === t);
  }
  if (opts.suites.length > 0) {
    const wanted = new Set(opts.suites);
    entries = entries.filter((s) => wanted.has(s.id));
  }
  return entries;
}

function walkFiles(dir) {
  const results = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === 'target' || entry.name === '.artifacts') {
      continue;
    }
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...walkFiles(full));
    } else if (entry.isFile()) {
      results.push(full);
    }
  }
  return results;
}

async function runListMode(opts) {
  process.env.TG_ARCHIVE_E2E_LIST_ONLY = '1';
  const selected = selectRegistryEntries(opts);
  const filterRe = opts.filter ? new RegExp(opts.filter, 'i') : null;

  let readyCases = 0;
  let pendingCases = 0;
  let implementedSuites = 0;
  let pendingSuites = 0;
  let totalExpectedCases = 0;
  const suitesPayload = [];

  for (const suite of selected) {
    const absPath = path.join(TESTS_DIR, suite.file);
    totalExpectedCases += suite.expectedCount;

    if (!fs.existsSync(absPath)) {
      pendingSuites += 1;
      pendingCases += suite.expectedCount;
      suitesPayload.push({
        id: suite.id,
        tier: suite.tier,
        features: suite.features,
        status: 'PENDING_SUITE',
        expectedCount: suite.expectedCount,
        file: suite.file,
        cases: [],
      });
      continue;
    }

    const mod = await import(pathToFileURL(absPath).href);
    if (!Array.isArray(mod.SUITE_CASES)) {
      throw new Error(`Suite ${suite.file} must export SUITE_CASES array`);
    }
    implementedSuites += 1;
    const cases = filterRe
      ? mod.SUITE_CASES.filter(
          (c) => filterRe.test(c.id) || filterRe.test(c.feature) || filterRe.test(c.description),
        )
      : mod.SUITE_CASES;

    readyCases += cases.length;
    suitesPayload.push({
      id: suite.id,
      tier: suite.tier,
      features: suite.features,
      status: 'READY',
      expectedCount: suite.expectedCount,
      file: suite.file,
      cases,
    });
  }

  if (opts.json) {
    process.stdout.write(
      `${JSON.stringify(
        {
          totalExpectedCases,
          readyCases,
          pendingCases,
          implementedSuites,
          pendingSuites,
          suites: suitesPayload,
        },
        null,
        2,
      )}\n`,
    );
    return 0;
  }

  for (const suite of suitesPayload) {
    if (suite.status === 'PENDING_SUITE') {
      process.stdout.write(
        `${suite.id} | Tier ${suite.tier} | ${suite.features.join(',')} | [PENDING_SUITE expected=${suite.expectedCount}]\n`,
      );
      continue;
    }
    for (const c of suite.cases) {
      process.stdout.write(`${c.id} | Tier ${c.tier} | ${c.feature} | ${c.description}\n`);
    }
  }

  process.stdout.write(
    `\nSummary: ${readyCases} READY cases (${implementedSuites} suites), ${pendingCases} PENDING cases (${pendingSuites} suites), ${totalExpectedCases} total expected cases.\n`,
  );
  return 0;
}

async function runSelfCheck() {
  const checks = [];
  const runCheck = async (name, fn) => {
    const started = performance.now();
    try {
      const detail = await fn();
      const ms = (performance.now() - started).toFixed(1);
      checks.push({ name, ok: true, ms, detail: detail || 'ok' });
      process.stdout.write(`[PASS] ${name} (${ms} ms) - ${detail || 'ok'}\n`);
    } catch (err) {
      const ms = (performance.now() - started).toFixed(1);
      checks.push({ name, ok: false, ms, detail: err?.message || String(err) });
      process.stderr.write(`[FAIL] ${name} (${ms} ms) - ${err?.stack || err}\n`);
    }
  };

  // 1. R5 Harness Hygiene
  await runCheck('R5 Harness Hygiene Scan', async () => {
    const files = walkFiles(TESTS_DIR);
    assert(files.length >= 8, `expected >= 8 files under tests/, found ${files.length}`);
    for (const f of files) {
      const text = fs.readFileSync(f, 'utf8');
      assertR5Neutral(text, path.relative(TESTS_DIR, f));
    }
    // Negative checks on assertR5Neutral using dynamically constructed inputs
    const badPath = ['C:', 'Users', 'demo_person', 'Documents'].join('\\');
    assert.throws(() => assertR5Neutral(badPath, 'neg-path'), /R5 violation/);
    const badJsonPath = ['C:', 'Users', 'demo_person', 'docs'].join('\\\\');
    assert.throws(() => assertR5Neutral(badJsonPath, 'neg-json-path'), /R5 violation/);
    const badCjkPath = ['C:', 'Users', '示例用户', 'Documents'].join('\\');
    assert.throws(() => assertR5Neutral(badCjkPath, 'neg-cjk-path'), /R5 violation/);

    const badKey = 'a'.repeat(512);
    assert.throws(() => assertR5Neutral(badKey, 'neg-key'), /R5 violation/);
    assert.throws(() => assertR5Neutral(`0x${'a'.repeat(512)}`, 'neg-key-0x'), /R5 violation/);
    assert.throws(() => assertR5Neutral(`key_${'b'.repeat(512)}`, 'neg-key-prefix'), /R5 violation/);
    assert.throws(() => assertR5Neutral(`a${'b'.repeat(512)}`, 'neg-key-513'), /R5 violation/);

    // Positive checks for allowed paths and shorter hex strings
    assertR5Neutral(['C:', 'Users', 'Public', 'Documents'].join('\\'), 'pos-public');
    assertR5Neutral(['C:', 'Users', '<placeholder>', 'tdata'].join('\\'), 'pos-placeholder');
    assertR5Neutral('a'.repeat(64), 'pos-sha256');
    return `scanned ${files.length} files clean`;
  });

  // 2. 5k Synthetic Dialogs + node:sqlite < 100ms + TempDir cleanup
  await runCheck('5k Synthetic Dialogs & SQLite <100ms + Temp Cleanup', async () => {
    const dataset = generateSyntheticDialogs(5000);
    assert.equal(dataset.dialogs.length, 5000);
    const typeCounts = new Map();
    for (const d of dataset.dialogs) {
      typeCounts.set(d.chat_type, (typeCounts.get(d.chat_type) || 0) + 1);
    }
    for (const ct of CHAT_TYPES) {
      assert.equal(typeCounts.get(ct), 1000, `expected 1000 dialogs for ${ct}`);
    }

    let leakedPath = null;
    await withTempDir('selfcheck-db', async (dir) => {
      leakedPath = dir;
      const dbPath = path.join(dir, 'app.db');
      const db = createSyntheticAppDb(dbPath, dataset);
      try {
        const t1 = performance.now();
        const kwRows = querySyntheticAppDb(db, { keyword: '项目讨论群' });
        const d1 = performance.now() - t1;
        assert(kwRows.length > 0, 'CJK keyword query must return matches');
        assert(d1 < 100, `CJK keyword query took ${d1.toFixed(2)} ms (>= 100 ms)`);

        const t2 = performance.now();
        const folderRows = querySyntheticAppDb(db, {
          folder: '常用群组',
          chat_types: ['private_group', 'supergroup'],
        });
        const d2 = performance.now() - t2;
        assert(folderRows.length > 0, 'folder + chat_types query must return matches');
        assert(d2 < 100, `folder + chat_types query took ${d2.toFixed(2)} ms (>= 100 ms)`);

        const t3 = performance.now();
        const rangeRows = querySyntheticAppDb(db, {
          start_ts: dataset.baseTs - 7 * 86400,
          end_ts: dataset.baseTs,
        });
        const d3 = performance.now() - t3;
        assert(rangeRows.length > 0, 'date range query must return matches');
        assert(d3 < 100, `date range query took ${d3.toFixed(2)} ms (>= 100 ms)`);
      } finally {
        db.close();
      }
    });
    assert(!fs.existsSync(leakedPath), 'withTempDir must remove temp dir after normal completion');

    let errorPath = null;
    await assert.rejects(
      withTempDir('selfcheck-err', async (dir) => {
        errorPath = dir;
        throw new Error('intentional cleanup test');
      }),
      /intentional cleanup test/,
    );
    assert(!fs.existsSync(errorPath), 'withTempDir must remove temp dir after thrown error');
    return '5000 rows seeded; 3 queries < 100ms; temp cleanup verified';
  });

  // 3. Loopback HTTP CONNECT & RFC 1928 SOCKS5 proxies
  await runCheck('Loopback HTTP CONNECT & SOCKS5 Proxies', async () => {
    const echo = await startEchoServer();
    const httpProxy = await startHttpConnectProxy({
      requireAuth: { username: 'proxy_user', password: 'proxy_pass' },
    });
    const socksProxy = await startSocks5Proxy({
      requireAuth: { username: 's5_user', password: 's5_pass' },
    });

    try {
      // Unauthenticated HTTP CONNECT must fail with 407
      await assert.rejects(
        connectViaHttpConnect({
          proxyPort: httpProxy.port,
          targetHost: '127.0.0.1',
          targetPort: echo.port,
        }),
        /407/,
      );
      assert.equal(httpProxy.stats.rejectedAuth, 1);

      // Authenticated HTTP CONNECT tunnel roundtrip
      const httpTun = await connectViaHttpConnect({
        proxyPort: httpProxy.port,
        targetHost: '127.0.0.1',
        targetPort: echo.port,
        auth: { username: 'proxy_user', password: 'proxy_pass' },
      });
      const httpEcho = await new Promise((resolve, reject) => {
        httpTun.socket.once('error', reject);
        httpTun.socket.once('data', (d) => resolve(d.toString('utf8')));
        httpTun.socket.write('ping-http-connect');
      });
      httpTun.socket.destroy();
      assert.equal(httpEcho, 'ping-http-connect');

      // Wrong SOCKS5 credentials must fail
      await assert.rejects(
        connectViaSocks5({
          proxyPort: socksProxy.port,
          targetHost: '127.0.0.1',
          targetPort: echo.port,
          auth: { username: 's5_user', password: 'wrong' },
        }),
        /authentication failed/,
      );
      assert.equal(socksProxy.stats.rejectedAuth, 1);

      // Authenticated SOCKS5 tunnel roundtrip
      const s5Tun = await connectViaSocks5({
        proxyPort: socksProxy.port,
        targetHost: '127.0.0.1',
        targetPort: echo.port,
        auth: { username: 's5_user', password: 's5_pass' },
      });
      const s5Echo = await new Promise((resolve, reject) => {
        s5Tun.socket.once('error', reject);
        s5Tun.socket.once('data', (d) => resolve(d.toString('utf8')));
        s5Tun.socket.write('ping-socks5-rfc1928');
      });
      s5Tun.socket.destroy();
      assert.equal(s5Echo, 'ping-socks5-rfc1928');
      assert.equal(socksProxy.stats.connections.length, 1);

      // Malformed HTTP CONNECT port (e.g. 80abc) must return 400 Bad Request (not 502)
      const badPortStatus = await new Promise((resolve, reject) => {
        const sock = net.connect(httpProxy.port, '127.0.0.1', () => {
          const authTok = Buffer.from('proxy_user:proxy_pass', 'utf8').toString('base64');
          sock.write(
            `CONNECT 127.0.0.1:80abc HTTP/1.1\r\nHost: 127.0.0.1:80abc\r\nProxy-Authorization: Basic ${authTok}\r\n\r\n`,
          );
        });
        let raw = '';
        const timer = setTimeout(() => {
          sock.destroy();
          reject(new Error('HTTP CONNECT malformed port timed out'));
        }, 1000);
        sock.on('data', (chunk) => {
          raw += chunk.toString('utf8');
          if (raw.includes('\r\n')) {
            clearTimeout(timer);
            sock.destroy();
            resolve(raw.split('\r\n')[0]);
          }
        });
        sock.once('error', (err) => {
          clearTimeout(timer);
          reject(err);
        });
      });
      assert(badPortStatus.startsWith('HTTP/1.1 400'), `expected 400 Bad Request, got: ${badPortStatus}`);

      // Invalid SOCKS5 auth subVer (0x02 != 0x01) must reply [0x01, 0x01] and close promptly without hanging
      const badSubVerResult = await new Promise((resolve, reject) => {
        const sock = net.connect(socksProxy.port, '127.0.0.1', () => {
          sock.write(Buffer.from([0x05, 0x01, 0x02]));
        });
        let stage = 'greeting';
        let buf = Buffer.alloc(0);
        let authReply = null;
        const timer = setTimeout(() => {
          sock.destroy();
          reject(new Error('SOCKS5 invalid subVer hung instead of closing'));
        }, 1000);
        sock.on('data', (chunk) => {
          buf = Buffer.concat([buf, chunk]);
          if (stage === 'greeting' && buf.length >= 2) {
            assert.deepEqual([...buf.subarray(0, 2)], [0x05, 0x02]);
            buf = buf.subarray(2);
            stage = 'auth';
            sock.write(Buffer.from([0x02, 0x01, 0x61, 0x01, 0x62]));
          } else if (stage === 'auth' && buf.length >= 2) {
            authReply = [...buf.subarray(0, 2)];
          }
        });
        sock.once('end', () => {
          clearTimeout(timer);
          resolve({ authReply });
        });
        sock.once('close', () => {
          clearTimeout(timer);
          resolve({ authReply });
        });
        sock.once('error', (err) => {
          clearTimeout(timer);
          reject(err);
        });
      });
      assert.deepEqual(badSubVerResult.authReply, [0x01, 0x01]);

      // IPv6 ::1 echo + SOCKS5 atyp=0x04 roundtrip (if host supports IPv6 loopback)
      let ipv6Note = 'ipv6-skipped';
      let echo6 = null;
      try {
        echo6 = await startEchoServer('::1');
      } catch (err) {
        if (err?.code !== 'EAFNOSUPPORT' && err?.code !== 'EADDRNOTAVAIL') {
          throw err;
        }
      }
      if (echo6) {
        try {
          const s5v6 = await connectViaSocks5({
            proxyPort: socksProxy.port,
            targetHost: '::1',
            targetPort: echo6.port,
            auth: { username: 's5_user', password: 's5_pass' },
            atyp: 0x04,
          });
          const s5v6Echo = await new Promise((resolve, reject) => {
            s5v6.socket.once('error', reject);
            s5v6.socket.once('data', (d) => resolve(d.toString('utf8')));
            s5v6.socket.write('ping-socks5-ipv6');
          });
          s5v6.socket.destroy();
          assert.equal(s5v6Echo, 'ping-socks5-ipv6');
          ipv6Note = `ipv6-ok:${echo6.port}`;
        } finally {
          await echo6.close();
        }
      }

      return `HTTP CONNECT + SOCKS5 tunnels verified via echo port ${echo.port} (${ipv6Note})`;
    } finally {
      await socksProxy.close();
      await httpProxy.close();
      await echo.close();
    }
  });

  // 4. Dummy child process lifecycle & force-kill
  await runCheck('Dummy Process Lifecycle & Isolation', async () => {
    const p1 = await spawnDummyProcess({ args: ['-workdir', 'synthetic_a'], hangMode: false });
    const p2 = await spawnDummyProcess({ args: ['-workdir', 'synthetic_b'], hangMode: true });
    try {
      assert.equal(isPidAlive(p1.pid), true);
      assert.equal(isPidAlive(p2.pid), true);

      const exitRes = await p1.requestGracefulExit(2000);
      assert.equal(exitRes.exited, true);
      assert.equal(isPidAlive(p1.pid), false);
      assert.equal(isPidAlive(p2.pid), true, 'unrelated process must remain alive');

      const hangRes = await p2.requestGracefulExit(250);
      assert.equal(hangRes.exited, false, 'hangMode process should resist graceful exit');
      await p2.forceKill();
      assert.equal(isPidAlive(p2.pid), false, 'forceKill must terminate hung process');
      return `graceful + isolated forceKill verified (pids ${p1.pid}, ${p2.pid})`;
    } finally {
      await p1.forceKill();
      await p2.forceKill();
    }
  });

  // 5. Schema & Windows Path Validators
  await runCheck('Schema & Windows Path Validators', async () => {
    const dataset = generateSyntheticDialogs(5);
    validateClientWithAccounts(dataset.clients[0]);
    validateDialogItem(dataset.dialogs[0]);

    // Reject secret fields (snake_case, camelCase, prefixed/hex variants)
    for (const secretKey of ['auth_key', 'authKey', 'authKeyBytes', 'auth_key_hex', 'session_key', 'passcodePlain']) {
      const badClient = structuredClone(dataset.clients[0]);
      badClient.accounts[0][secretKey] = 'deadbeef';
      assert.throws(() => validateClientWithAccounts(badClient), /Forbidden secret field/);
    }
    const lockedClient = structuredClone(dataset.clients[0]);
    lockedClient.passcode_locked = true;
    lockedClient.passcode_unlocked = false;
    validateClientWithAccounts(lockedClient);

    const summary = {
      run_id: 'run_selfcheck',
      started_at: 1_764_547_100,
      finished_at: 1_764_547_200,
      output_dir: 'exports/run_selfcheck',
      total_dialogs: 1,
      exported_dialogs: 1,
      failed_dialogs: 0,
      total_messages: 5,
      total_media: 1,
      status: 'completed',
      errors: [],
    };
    validateExportRunSummary(summary);
    validateSummaryJson({
      schema_version: 1,
      run_id: 'run_selfcheck',
      status: 'completed',
      started_at: 1_764_547_100,
      started_at_iso: '2025-12-01T07:58:20+08:00',
      finished_at: 1_764_547_200,
      finished_at_iso: '2025-12-01T08:00:00+08:00',
      timezone_offset_minutes: 480,
      timezone_label: 'UTC+08:00',
      export_window: {
        start_ts: null,
        end_ts: null,
        start_iso: null,
        end_iso: null,
        incremental: false,
        timezone_offset_minutes: 480,
        timezone_label: 'UTC+08:00',
      },
      media_policy: 'documents_and_images',
      max_file_size_mb: 50,
      export_markdown: true,
      export_jsonl: true,
      accounts: [
        {
          account_id: 'acc_1001',
          client_id: 'client_alpha',
          user_id: 100_001_001,
          display_name: 'Alice',
          username: 'alice_dev',
        },
      ],
      dialogs: [
        {
          account_id: 'acc_1001',
          peer_id: 1000000,
          title: '项目讨论群',
          chat_type: 'supergroup',
          rel_path: 'Alice_100001001/group_1000000',
          status: 'completed',
          message_count: 5,
          media_downloaded: 1,
          media_skipped: 0,
          media_failed: 0,
          error: null,
        },
      ],
      totals: {
        total_dialogs: 1,
        exported_dialogs: 1,
        failed_dialogs: 0,
        total_messages: 5,
        total_media_downloaded: 1,
        total_media_skipped: 0,
        total_media_failed: 0,
      },
      errors: [],
    });
    validateManifestJson({
      schema_version: 1,
      run_id: 'run_selfcheck',
      account: {
        id: 'acc_1001',
        client_id: 'client_alpha',
        user_id: 100_001_001,
        display_name: 'Alice',
        username: 'alice_dev',
      },
      dialog: {
        peer_id: 1000000,
        title: '项目讨论群',
        username: 'project_chat',
        chat_type: 'supergroup',
        folders: ['常用群组'],
      },
      export_window: {
        start_ts: null,
        end_ts: null,
        start_iso: null,
        end_iso: null,
        incremental: true,
        timezone_offset_minutes: 480,
        timezone_label: 'UTC+08:00',
      },
      stats: {
        message_count: 5,
        media_total: 1,
        media_downloaded: 1,
        media_skipped: 0,
        media_failed: 0,
        first_message_at: 1_764_547_100,
        last_message_at: 1_764_547_150,
        watermark_before_msg_id: 40,
        watermark_after_msg_id: 50,
      },
      files: {
        markdown: 'chat.md',
        jsonl: 'messages.jsonl',
        media_dir: 'media',
      },
      speakers: {
        '100001001': {
          user_id: 100_001_001,
          name: 'Alice',
          username: 'alice_dev',
          is_bot: false,
          speaker_type: 'user',
          rank: null,
        },
      },
      attachments: [
        {
          msg_id: 50,
          attachment_index: 0,
          kind: 'document',
          original_filename: 'notes.pdf',
          mime_type: 'application/pdf',
          size_bytes: 1024,
          status: 'downloaded',
          reason: null,
          rel_path: 'media/50_notes.pdf',
        },
      ],
    });
    validateMessagesJsonl(
      JSON.stringify({
        msg_id: 1,
        timestamp: 1_764_547_150,
        datetime: '2025-12-01T07:59:10+08:00',
        sender_id: 100_001_001,
        sender_name: 'Alice',
        sender_username: 'alice_dev',
        reply_to_msg_id: null,
        reply_snippet: null,
        fwd_from: null,
        edited_at: null,
        topic_id: null,
        topic_title: null,
        text: 'Hello',
        is_service: false,
        service_action: null,
        attachments: [],
      }),
    );
    validateChatMarkdown('# 项目讨论群\n\n- 2025-12-01 08:00 Alice: Hello\n');

    assert.equal(validateWindowsSafePath('acc_1001\\chat_100\\media\\notes.pdf').valid, true);
    for (const bad of ['CON', 'CON .txt', 'nul.txt', 'COM1', 'LPT9', 'bad<name>.md', 'trail.', 'space ', 'a/b/../c']) {
      assert.equal(validateWindowsSafePath(bad).valid, false, `must reject "${bad}"`);
    }
    // Exact MAX_PATH boundary: base "D:\e" (4) + "\" (1) + 254 = 259 (valid) vs + 255 = 260 (invalid)
    const max254Rel = `${'a'.repeat(250)}.txt`;
    const over255Rel = `${'a'.repeat(251)}.txt`;
    assert.equal(validateWindowsSafePath(max254Rel, 'D:\\e').valid, true, '259-char path must be valid');
    assert.equal(validateWindowsSafePath(over255Rel, 'D:\\e').valid, false, '260-char path must be invalid');
    return 'models, bundle schemas, and Windows path constraints verified';
  });

  // 6. Headless Edge/Chrome + tauri_mock.mjs 5k bridge (exercising real @tauri-apps/api/core.js when present)
  await runCheck('Playwright Headless Browser + Tauri 5k Mock Bridge', async () => {
    const tauriApiRoot = path.join(WORKSPACE_ROOT, 'node_modules', '@tauri-apps', 'api');
    const hasRealTauriApi = fs.existsSync(path.join(tauriApiRoot, 'core.js'));

    const server = http.createServer((req, res) => {
      const reqPath = (req.url || '/').split('?')[0];
      if (reqPath === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      if (reqPath === '/' || reqPath === '/index.html') {
        res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(
          '<!doctype html><html><head><meta charset="utf-8"><title>tg-archive mock probe</title></head><body><main id="app">ready</main></body></html>',
        );
        return;
      }
      if (hasRealTauriApi && reqPath.startsWith('/tauri-api/')) {
        const rel = reqPath.slice('/tauri-api/'.length).replace(/^\/+/, '');
        const resolved = path.resolve(tauriApiRoot, rel);
        if (
          resolved !== tauriApiRoot &&
          !resolved.startsWith(`${tauriApiRoot}${path.sep}`)
        ) {
          res.writeHead(403);
          res.end('Forbidden');
          return;
        }
        if (fs.existsSync(resolved) && fs.statSync(resolved).isFile()) {
          res.writeHead(200, { 'Content-Type': 'application/javascript; charset=utf-8' });
          fs.createReadStream(resolved).pipe(res);
          return;
        }
      }
      res.writeHead(404);
      res.end('Not Found');
    });

    await new Promise((resolve, reject) => {
      server.once('error', reject);
      server.listen(0, '127.0.0.1', resolve);
    });
    const addr = server.address();
    const baseUrl = `http://127.0.0.1:${addr.port}/`;

    const session = await launchBrowserSession({
      viewport: { width: 1024, height: 680 },
      colorScheme: 'light',
    });
    try {
      const seed = generateSyntheticDialogs(5000);
      const customClients = structuredClone(seed.clients);
      customClients[1].passcode_locked = true;
      customClients[1].passcode_unlocked = false;
      customClients.push({
        id: 'client_gamma',
        display_name: '桌面客户端 Gamma',
        tdata_path: 'D:\\synthetic\\portable_gamma\\tdata',
        exe_path: null,
        launch_args: [],
        proxy: { mode: 'direct', custom_url: null },
        auto_restart_client: false,
        running_pid: null,
        passcode_locked: true,
        passcode_unlocked: false,
        accounts: [],
      });

      await injectTauriMock(session.page, {
        clients: customClients,
        dialogs: seed.dialogs,
        passcodes: { client_beta: 'secret-pass' },
      });
      await session.page.goto(baseUrl);

      const result = await session.page.evaluate(async (useRealApi) => {
        let invoke;
        let Channel;
        let isTauri;

        if (useRealApi) {
          const core = await import('/tauri-api/core.js');
          invoke = core.invoke;
          Channel = core.Channel;
          isTauri = core.isTauri;
        } else {
          isTauri = () => !!window.isTauri;
          invoke = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args);
          Channel = class StrictChannel {
            constructor(onmessage) {
              let nextIdx = 0;
              this.onmessage = onmessage;
              this.id = window.__TAURI_INTERNALS__.transformCallback((raw) => {
                if (raw.index !== nextIdx) {
                  throw new Error(`Expected 0-based channel index ${nextIdx}, got ${raw.index}`);
                }
                nextIdx += 1;
                if (this.onmessage) this.onmessage(raw.message);
              });
            }
            toJSON() {
              return `__CHANNEL__:${this.id}`;
            }
          };
        }

        const tauriFlag = isTauri();
        const clients = await invoke('scan_local_clients');
        const filtered = await invoke('query_cached_dialogs', {
          filter: {
            account_ids: [],
            start_ts: null,
            end_ts: null,
            chat_types: ['private_group'],
            folder: '常用群组',
            keyword: 'Alpha-Sentinel',
          },
        });

        const alphaEvents = [];
        const alphaCh = new Channel((evt) => alphaEvents.push(evt));
        const syncedAlpha = await invoke('sync_active_dialogs', {
          req: {
            client_id: 'client_alpha',
            account_ids: [],
            start_ts: null,
            end_ts: null,
            chat_types: [],
            force_close_running: false,
          },
          onProgress: alphaCh,
        });

        let wrongPassCode = null;
        try {
          await invoke('unlock_client_passcode', { client_id: 'client_beta', passcode: 'wrong' });
        } catch (err) {
          wrongPassCode = err?.code ?? null;
        }

        let unsetPassCode = null;
        try {
          await invoke('unlock_client_passcode', { client_id: 'client_gamma', passcode: 'anything' });
        } catch (err) {
          unsetPassCode = err?.code ?? null;
        }

        await invoke('unlock_client_passcode', { client_id: 'client_beta', passcode: 'secret-pass' });
        const betaEvents = [];
        const betaCh = new Channel((evt) => betaEvents.push(evt));
        const syncedBeta = await invoke('sync_active_dialogs', {
          req: {
            client_id: 'client_beta',
            account_ids: [],
            start_ts: null,
            end_ts: null,
            chat_types: [],
            force_close_running: false,
          },
          onProgress: betaCh,
        });

        let badProxyCode = null;
        try {
          await invoke('update_client_settings', {
            client_id: 'client_alpha',
            display_name: '桌面客户端 Alpha',
            proxy: { mode: 'custom', custom_url: 'not-a-url' },
            auto_restart_client: true,
          });
        } catch (err) {
          badProxyCode = err?.code ?? null;
        }

        let portlessProxyCode = null;
        try {
          await invoke('update_client_settings', {
            client_id: 'client_alpha',
            display_name: '桌面客户端 Alpha',
            proxy: { mode: 'custom', custom_url: 'http://127.0.0.1' },
            auto_restart_client: true,
          });
        } catch (err) {
          portlessProxyCode = err?.code ?? null;
        }

        const bareHostProxy = await invoke('update_client_settings', {
          client_id: 'client_alpha',
          display_name: '桌面客户端 Alpha',
          proxy: { mode: 'custom', custom_url: '127.0.0.1:7890' },
          auto_restart_client: true,
        });

        const exportEvents = [];
        const exportCh = new Channel((evt) => exportEvents.push(evt));
        const targets = syncedAlpha.slice(0, 10).map((d) => ({
          account_id: d.account_id,
          peer_id: d.peer_id,
        }));
        const exportPromise = invoke('start_export_task', {
          req: {
            targets,
            start_ts: null,
            end_ts: null,
            incremental: false,
            media_policy: 'documents_and_images',
            max_file_size_mb: 50,
            export_markdown: true,
            export_jsonl: true,
            output_dir: 'D:\\synthetic\\exports',
            timezone_offset_minutes: 480,
            force_close_running: false,
          },
          onProgress: exportCh,
        });
        await new Promise((r) => setTimeout(r, 15));
        await invoke('cancel_active_task');
        let exportCancelCode = null;
        try {
          await exportPromise;
        } catch (err) {
          exportCancelCode = err?.code ?? null;
        }
        const exportHistory = await invoke('get_export_history', {});
        const exportSummary =
          exportEvents.find((e) => e.event === 'run_finished')?.summary ?? exportHistory[0] ?? null;

        return {
          tauriFlag,
          clientCount: clients.length,
          filteredCount: filtered.length,
          filteredTitle: filtered[0]?.title ?? null,
          alphaAccounts: [...new Set(syncedAlpha.map((d) => d.account_id))].sort(),
          alphaEventsCount: alphaEvents.length,
          alphaFirst: alphaEvents[0]?.event ?? null,
          alphaLast: alphaEvents[alphaEvents.length - 1]?.event ?? null,
          betaEventsCount: betaEvents.length,
          betaFirst: betaEvents[0]?.event ?? null,
          betaLast: betaEvents[betaEvents.length - 1]?.event ?? null,
          betaSyncedCount: syncedBeta.length,
          wrongPassCode,
          unsetPassCode,
          badProxyCode,
          portlessProxyCode,
          bareHostProxyUrl: bareHostProxy?.proxy?.custom_url ?? null,
          exportCancelCode,
          exportStatus: exportSummary?.status ?? null,
          exportHistoryStatus: exportHistory[0]?.status ?? null,
          exportExportedDialogs: exportSummary?.exported_dialogs ?? null,
          exportEventNames: exportEvents.map((e) => e.event),
        };
      }, hasRealTauriApi);

      assert.equal(result.tauriFlag, true);
      assert.equal(result.clientCount, 3);
      assert.equal(result.filteredCount, 1);
      assert.equal(result.filteredTitle, '项目讨论群 Alpha-Sentinel');
      assert.deepEqual(result.alphaAccounts, ['acc_1001', 'acc_1002']);
      assert(result.alphaEventsCount >= 4);
      assert.equal(result.alphaFirst, 'started');
      assert.equal(result.alphaLast, 'finished');
      assert(result.betaEventsCount >= 4);
      assert.equal(result.betaFirst, 'started');
      assert.equal(result.betaLast, 'finished');
      assert(result.betaSyncedCount > 0);
      assert.equal(result.wrongPassCode, 'invalid_passcode');
      assert.equal(result.unsetPassCode, 'invalid_passcode');
      assert.equal(result.badProxyCode, 'proxy_config_error');
      assert.equal(result.portlessProxyCode, 'proxy_config_error');
      assert.equal(result.bareHostProxyUrl, '127.0.0.1:7890');
      assert.equal(result.exportCancelCode, 'cancelled');
      assert.equal(result.exportStatus, 'cancelled');
      assert.equal(result.exportHistoryStatus, 'cancelled');
      assert(result.exportExportedDialogs < 10, 'cancelled export must stop early');
      assert(result.exportEventNames.includes('run_started'));
      assert(result.exportEventNames.includes('cancelling'));
      assert(result.exportEventNames.includes('run_finished'));
      assert.deepEqual(session.consoleErrors, []);
      assert.deepEqual(session.pageErrors, []);
      return `${path.basename(session.executablePath)} bridge verified (${hasRealTauriApi ? '@tauri-apps/api/core.js' : 'strict-fallback'}, ${result.alphaEventsCount}+${result.betaEventsCount} channel events, async cancel=${result.exportExportedDialogs}/10)`;
    } finally {
      await session.close();
      await new Promise((resolve) => server.close(() => resolve()));
    }
  });

  cleanupArtifactsIfEmpty();
  const failed = checks.filter((c) => !c.ok);
  process.stdout.write(
    `\nSelf-check summary: ${checks.length - failed.length}/${checks.length} passed.\n`,
  );
  return failed.length === 0 ? 0 : 1;
}

async function runNormalTierMode(opts) {
  process.env.TG_ARCHIVE_WORKSPACE = WORKSPACE_ROOT;
  delete process.env.TG_ARCHIVE_E2E_LIST_ONLY;

  const selected = selectRegistryEntries(opts);
  if (selected.length === 0) {
    process.stderr.write('No suites matched the requested --tier / --suite filters.\n');
    return 1;
  }

  const missing = [];
  const files = [];
  for (const suite of selected) {
    const absPath = path.join(TESTS_DIR, suite.file);
    if (!fs.existsSync(absPath)) {
      missing.push(suite.file);
    } else {
      files.push(absPath);
    }
  }

  if (missing.length > 0) {
    process.stderr.write(
      `Missing suite file(s) for requested tier: ${missing.join(', ')}\n`,
    );
    return 1;
  }

  const testNamePatterns = opts.filter ? [new RegExp(opts.filter, 'i')] : undefined;
  const stream = runNodeTests({
    files,
    testNamePatterns,
    concurrency: false,
  });

  let passCount = 0;
  let failCount = 0;
  let skipCount = 0;
  let cancelledCount = 0;

  stream.on('test:pass', (data) => {
    if (data.nesting === 0) {
      passCount += 1;
    }
  });
  stream.on('test:fail', (data) => {
    if (data.nesting === 0) {
      failCount += 1;
    }
    if (data.details?.error?.code === 'ERR_TEST_FAILURE' && data.details?.error?.failureType === 'testCodeFailure') {
      // counted via test:fail
    }
  });
  stream.on('test:skip', (data) => {
    if (data.nesting === 0) {
      skipCount += 1;
    }
  });
  stream.on('test:cancelled', () => {
    cancelledCount += 1;
  });

  stream.compose(specReporter).pipe(process.stdout);

  await new Promise((resolve, reject) => {
    stream.once('end', resolve);
    stream.once('error', reject);
  });

  cleanupArtifactsIfEmpty();

  const total = passCount + failCount + skipCount;
  process.stdout.write(
    `\nE2E Run Summary: total=${total}, passed=${passCount}, failed=${failCount}, skipped=${skipCount}, cancelled=${cancelledCount}\n`,
  );

  if (failCount > 0 || cancelledCount > 0 || passCount === 0) {
    return 1;
  }
  return 0;
}

async function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    process.stderr.write(`${err.message}\n`);
    printUsage(process.stderr);
    process.exitCode = 2;
    return;
  }

  if (opts.help) {
    printUsage(process.stdout);
    process.exitCode = 0;
    return;
  }

  if (opts.list) {
    process.exitCode = await runListMode(opts);
    return;
  }

  if (opts.selfCheck) {
    process.exitCode = await runSelfCheck();
    return;
  }

  process.exitCode = await runNormalTierMode(opts);
}

const selfPath = path.resolve(fileURLToPath(import.meta.url));
const argPath = process.argv[1] ? path.resolve(process.argv[1]) : '';
const isEntrypoint =
  argPath &&
  (process.platform === 'win32'
    ? argPath.toLowerCase() === selfPath.toLowerCase()
    : argPath === selfPath);
if (isEntrypoint) {
  await main();
}
