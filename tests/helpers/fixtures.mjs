import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

export const TESTS_DIR = path.resolve(__dirname, '..');
export const WORKSPACE_ROOT = path.resolve(TESTS_DIR, '..');
export const ARTIFACTS_DIR = path.join(TESTS_DIR, '.artifacts');

export const CHAT_TYPES = Object.freeze([
  'private_group',
  'supergroup',
  'basic_group',
  'channel',
  'direct_message',
]);

export const MEDIA_POLICIES = Object.freeze([
  'all',
  'documents_and_images',
  'images_only',
  'documents_only',
  'metadata_only',
]);

export const PROXY_MODES = Object.freeze(['system', 'direct', 'custom']);

export const NEUTRAL_TITLES = Object.freeze([
  '项目讨论群',
  '研发同步群',
  '技术交流频道',
  '日常备忘',
  '开源社区群',
  '架构评审组',
  '文档整理频道',
  '测试反馈群',
  'Project Discussion',
  'Engineering Sync',
  'Release Announcements',
  'General Notes',
]);

export const NEUTRAL_USERS = Object.freeze([
  { name: 'Alice', username: 'alice_dev' },
  { name: 'Bob', username: 'bob_eng' },
  { name: 'Carol', username: 'carol_qa' },
  { name: 'Dave', username: 'dave_ops' },
  { name: 'Eve', username: 'eve_docs' },
  { name: 'Frank', username: 'frank_ui' },
]);

export const NEUTRAL_MEDIA_FILES = Object.freeze([
  'notes.pdf',
  'report.xlsx',
  'diagram.png',
  'archive.zip',
  'readme.md',
  'changelog.txt',
]);

export const NEUTRAL_FOLDERS = Object.freeze([
  '常用群组',
  '技术频道',
  '项目归档',
  'General',
  'Updates',
]);

// SHA-256 digests of forbidden R5 industry/workflow terms (encoded as hashes so
// the test harness itself never stores literal forbidden terms).
const FORBIDDEN_TERM_HASHES = new Set([
  'dd1356f0cd25048c49129841cdc443145b20c186a0120f3b945311990cb6b6d2',
  '829ec4e688f3a181d50adea74ba091cd5b614aeaf3371b89790b842dc9ab8235',
  '81e6a7a0aabe7deb723367ed5960ab5f6d45898d78afa902ee8e91f4dc41d303',
  '97057b0b0bd76cb3519de8b83fef492315eaa372da5a85bedd4f9c494e16510e',
  'e4b423b189dd2ad0a3d2df876d3fd93865578c651fbf323c1a0786f126839a9d',
  'c77ea86b99bb777ec01a09fb4a3fc161277f1d76b176c22dfdc3a40700603725',
  '8c87fb3e11ee5ce1918d8dfc4d800bea8ef36bccdffffc437cdceec78a35ca4c',
  '24309192c5baf5fe903a8281d4c8af9e66f19fc0b722c263b4c341e601d2a530',
  '55a8927de4a11c8073dd5e3737e08d1c6bbe90367839713f90aac94b99d19c13',
  '71f9845cb17764e1495e3e4a84a39090c54b1e48e292bd8e2837734c119fa0d1',
]);

const PERSONAL_PATH_RE =
  /(?:^|[^A-Za-z0-9_])([A-Za-z]:(?:\\\\|\\|\/)Users(?:\\\\|\\|\/)|\/Users\/|\/home\/)(?!(?:Public|Default|All Users|Default User|runneradmin|<[^>]+>)(?:\\\\|\\|\/|["'\s`,;:\)\]\}]|$))[^\s\\\/"'`:;*?<>|\x00-\x1f]+/gi;
const RAW_AUTH_KEY_HEX_RE = /[0-9a-fA-F]{512,}/;

const cleanTokenCache = new Set();

function sha256Hex(value) {
  return crypto.createHash('sha256').update(value, 'utf8').digest('hex');
}

function isForbiddenHashCandidate(candidate) {
  if (cleanTokenCache.has(candidate)) {
    return false;
  }
  if (FORBIDDEN_TERM_HASHES.has(sha256Hex(candidate))) {
    return true;
  }
  if (cleanTokenCache.size > 50_000) {
    cleanTokenCache.clear();
  }
  cleanTokenCache.add(candidate);
  return false;
}

export function assertNotRealTdataPath(targetPath) {
  if (typeof targetPath !== 'string' || targetPath.trim() === '') {
    throw new Error('targetPath must be a non-empty string');
  }
  const appData = process.env.APPDATA || '';
  if (appData) {
    const realTdata = path.win32.normalize(
      path.win32.join(appData, 'Telegram Desktop', 'tdata'),
    ).toLowerCase();
    const resolved = path.win32.normalize(path.resolve(targetPath)).toLowerCase();
    if (resolved === realTdata || resolved.startsWith(`${realTdata}\\`)) {
      throw new Error(
        `Safety violation: offline/synthetic helper attempted to access real Telegram Desktop tdata (${resolved})`,
      );
    }
  }
}

export function assertR5Neutral(text, label = 'content') {
  if (typeof text !== 'string') {
    throw new Error(`assertR5Neutral(${label}): expected string`);
  }

  // 1. Check ASCII tokens (compound underscore, hyphenated, camelCase, space-separated) via SHA-256 digests
  const splitCamelAndDelim = (raw) =>
    raw
      .replace(/([a-z0-9])([A-Z])/g, '$1\0$2')
      .replace(/([A-Z]+)([A-Z][a-z])/g, '$1\0$2')
      .split(/[\0_.-]+/)
      .map((s) => s.toLowerCase())
      .filter((s) => s.length >= 2);

  const checkWordWindow = (words) => {
    for (let i = 0; i < words.length; i += 1) {
      const maxWin = Math.min(4, words.length - i);
      for (let len = 1; len <= maxWin; len += 1) {
        const slice = words.slice(i, i + len);
        if (len === 1) {
          if (slice[0].length >= 3 && isForbiddenHashCandidate(slice[0])) {
            throw new Error(`R5 violation in ${label}: forbidden ASCII identifier detected`);
          }
        } else {
          for (const sep of ['_', '-', ' ', '']) {
            const joined = slice.join(sep);
            if (joined.length >= 3 && isForbiddenHashCandidate(joined)) {
              throw new Error(`R5 violation in ${label}: forbidden ASCII compound term detected`);
            }
          }
        }
      }
    }
  };

  const asciiRuns = text.match(/[A-Za-z0-9_-]{3,}/g) || [];
  for (const run of asciiRuns) {
    checkWordWindow(splitCamelAndDelim(run));
  }
  for (const line of text.split(/\r?\n/)) {
    const lineWords = line.match(/[A-Za-z0-9]+/g) || [];
    if (lineWords.length >= 2) {
      checkWordWindow(lineWords.map((w) => w.toLowerCase()));
    }
  }

  // 2. Check CJK n-grams (lengths 2..6) inside contiguous CJK runs
  const cjkRuns = text.match(/[\u4e00-\u9fff]{2,}/g) || [];
  for (const run of cjkRuns) {
    const maxLen = Math.min(6, run.length);
    for (let len = 2; len <= maxLen; len += 1) {
      for (let i = 0; i <= run.length - len; i += 1) {
        const sub = run.slice(i, i + len);
        if (FORBIDDEN_TERM_HASHES.has(sha256Hex(sub))) {
          throw new Error(`R5 violation in ${label}: forbidden CJK term detected`);
        }
      }
    }
  }

  // 3. Check personal local path leaks
  PERSONAL_PATH_RE.lastIndex = 0;
  const pathMatch = PERSONAL_PATH_RE.exec(text);
  if (pathMatch) {
    throw new Error(
      `R5 violation in ${label}: personal local path pattern detected (${pathMatch[0].trim()})`,
    );
  }

  // 4. Check raw 256-byte (512-hex) auth key leaks
  if (RAW_AUTH_KEY_HEX_RE.test(text)) {
    throw new Error(`R5 violation in ${label}: 256-byte hex auth key pattern detected`);
  }

  return true;
}

function mulberry32(seed) {
  let a = seed >>> 0;
  return function next() {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function generateSyntheticDialogs(count = 5000, opts = {}) {
  const seed = Number.isInteger(opts.seed) ? opts.seed : 20261201;
  const baseTs = Number.isInteger(opts.baseTs) ? opts.baseTs : 1_764_547_200; // 2025-12-01T00:00:00Z
  const rand = mulberry32(seed);

  const accounts = [
    {
      id: 'acc_1001',
      client_id: 'client_alpha',
      slot_index: 0,
      user_id: 100001001,
      dc_id: 5,
      display_name: 'Alice',
      username: 'alice_dev',
      phone_masked: '+1000***0001',
      last_synced_at: baseTs,
    },
    {
      id: 'acc_1002',
      client_id: 'client_alpha',
      slot_index: 1,
      user_id: 100001002,
      dc_id: 2,
      display_name: 'Bob',
      username: 'bob_eng',
      phone_masked: '+1000***0002',
      last_synced_at: baseTs,
    },
    {
      id: 'acc_2001',
      client_id: 'client_beta',
      slot_index: 0,
      user_id: 200002001,
      dc_id: 1,
      display_name: 'Carol',
      username: 'carol_qa',
      phone_masked: '+1000***0003',
      last_synced_at: baseTs,
    },
  ];

  const clients = [
    {
      id: 'client_alpha',
      display_name: '桌面客户端 Alpha',
      tdata_path: 'D:\\synthetic\\portable_alpha\\tdata',
      exe_path: 'D:\\synthetic\\portable_alpha\\Telegram.exe',
      launch_args: ['-workdir', 'D:\\synthetic\\portable_alpha'],
      proxy: { mode: 'system', custom_url: null },
      auto_restart_client: true,
      running_pid: null,
      passcode_locked: false,
      passcode_unlocked: false,
      accounts: [accounts[0], accounts[1]],
    },
    {
      id: 'client_beta',
      display_name: '桌面客户端 Beta',
      tdata_path: 'D:\\synthetic\\portable_beta\\tdata',
      exe_path: 'D:\\synthetic\\portable_beta\\custom_client.exe',
      launch_args: ['-workdir', 'D:\\synthetic\\portable_beta\\profile'],
      proxy: { mode: 'direct', custom_url: null },
      auto_restart_client: true,
      running_pid: null,
      passcode_locked: false,
      passcode_unlocked: false,
      accounts: [accounts[2]],
    },
  ];

  const spanSeconds = 180 * 86400;
  const dialogs = new Array(count);

  for (let i = 0; i < count; i += 1) {
    const account = accounts[i % accounts.length];
    const chatType = CHAT_TYPES[i % CHAT_TYPES.length];
    const titlePrefix = NEUTRAL_TITLES[i % NEUTRAL_TITLES.length];
    const idxTag = String(i + 1).padStart(4, '0');

    let title = `${titlePrefix} #${idxTag}`;
    if (i === 0) {
      title = '项目讨论群 Alpha-Sentinel';
    } else if (i === 1) {
      title = '研发同步群 Beta-Sentinel';
    } else if (i === count - 1) {
      title = 'Engineering Sync Tail-Sentinel';
    }

    let folders = [];
    if (i === 0) {
      folders = ['常用群组', '项目归档'];
    } else if (i % 7 !== 0) {
      const f1 = NEUTRAL_FOLDERS[i % NEUTRAL_FOLDERS.length];
      const f2 = NEUTRAL_FOLDERS[(i + 2) % NEUTRAL_FOLDERS.length];
      folders = f1 === f2 ? [f1] : [f1, f2];
    }

    const offset = Math.floor(rand() * spanSeconds);
    const lastMessageAt =
      i === 0
        ? baseTs - 3600
        : i === count - 1
          ? baseTs - spanSeconds + 60
          : baseTs - offset;

    dialogs[i] = {
      account_id: account.id,
      peer_id: 1_000_000 + i,
      title,
      username: i % 5 === 4 ? `user_${idxTag}` : `chat_${idxTag}`,
      chat_type: chatType,
      folders,
      last_message_at: lastMessageAt,
      last_message_preview: `测试消息摘要 #${idxTag}: notes.pdf`,
      unread_count: i % 9,
      synced_at: baseTs,
    };
  }

  return { clients, accounts, dialogs, baseTs };
}

export function createSyntheticAppDb(dbPath, dataset = null) {
  if (dbPath !== ':memory:') {
    assertNotRealTdataPath(dbPath);
    fs.mkdirSync(path.dirname(dbPath), { recursive: true });
  }

  const data = dataset || generateSyntheticDialogs(5000);
  const db = new DatabaseSync(dbPath);
  db.exec(`
    PRAGMA foreign_keys = ON;
    CREATE TABLE IF NOT EXISTS clients (
      id TEXT PRIMARY KEY,
      display_name TEXT NOT NULL,
      tdata_path TEXT NOT NULL UNIQUE,
      exe_path TEXT,
      launch_args_json TEXT NOT NULL,
      proxy_mode TEXT NOT NULL,
      proxy_custom_url TEXT,
      auto_restart_client INTEGER NOT NULL,
      updated_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS accounts (
      id TEXT PRIMARY KEY,
      client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
      slot_index INTEGER NOT NULL,
      user_id INTEGER NOT NULL,
      dc_id INTEGER NOT NULL,
      display_name TEXT,
      username TEXT,
      phone_masked TEXT,
      last_synced_at INTEGER,
      UNIQUE(client_id, slot_index)
    );
    CREATE TABLE IF NOT EXISTS dialogs_cache (
      account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
      peer_id INTEGER NOT NULL,
      title TEXT NOT NULL,
      title_lower TEXT NOT NULL,
      username TEXT,
      username_lower TEXT,
      chat_type TEXT NOT NULL,
      folders_json TEXT NOT NULL,
      last_message_at INTEGER NOT NULL,
      last_message_preview TEXT NOT NULL,
      unread_count INTEGER NOT NULL,
      synced_at INTEGER NOT NULL,
      PRIMARY KEY (account_id, peer_id)
    );
    CREATE TABLE IF NOT EXISTS dialog_folders (
      account_id TEXT NOT NULL,
      peer_id INTEGER NOT NULL,
      folder_name TEXT NOT NULL,
      PRIMARY KEY (account_id, peer_id, folder_name),
      FOREIGN KEY (account_id, peer_id) REFERENCES dialogs_cache(account_id, peer_id) ON DELETE CASCADE
    );
    CREATE TABLE IF NOT EXISTS export_watermarks (
      account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
      peer_id INTEGER NOT NULL,
      last_exported_msg_id INTEGER NOT NULL,
      last_exported_ts INTEGER NOT NULL,
      updated_at INTEGER NOT NULL,
      PRIMARY KEY (account_id, peer_id)
    );
    CREATE TABLE IF NOT EXISTS export_runs (
      run_id TEXT PRIMARY KEY,
      started_at INTEGER NOT NULL,
      finished_at INTEGER NOT NULL,
      output_dir TEXT NOT NULL,
      total_dialogs INTEGER NOT NULL,
      exported_dialogs INTEGER NOT NULL,
      failed_dialogs INTEGER NOT NULL,
      total_messages INTEGER NOT NULL,
      total_media INTEGER NOT NULL,
      status TEXT NOT NULL,
      errors_json TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS scan_roots (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      path TEXT NOT NULL UNIQUE,
      created_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_dialogs_account_last_msg ON dialogs_cache(account_id, last_message_at DESC);
    CREATE INDEX IF NOT EXISTS idx_dialogs_last_msg ON dialogs_cache(last_message_at DESC);
    CREATE INDEX IF NOT EXISTS idx_dialogs_chat_type_last_msg ON dialogs_cache(chat_type, last_message_at DESC);
    CREATE INDEX IF NOT EXISTS idx_dialogs_title ON dialogs_cache(title);
    CREATE INDEX IF NOT EXISTS idx_dialog_folders_lookup ON dialog_folders(folder_name, account_id, peer_id);
  `);

  const insertClient = db.prepare(`
    INSERT INTO clients (id, display_name, tdata_path, exe_path, launch_args_json, proxy_mode, proxy_custom_url, auto_restart_client, updated_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertAccount = db.prepare(`
    INSERT INTO accounts (id, client_id, slot_index, user_id, dc_id, display_name, username, phone_masked, last_synced_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertDialog = db.prepare(`
    INSERT INTO dialogs_cache (account_id, peer_id, title, title_lower, username, username_lower, chat_type, folders_json, last_message_at, last_message_preview, unread_count, synced_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertFolder = db.prepare(`
    INSERT OR IGNORE INTO dialog_folders (account_id, peer_id, folder_name)
    VALUES (?, ?, ?)
  `);

  db.exec('BEGIN IMMEDIATE');
  try {
    for (const c of data.clients) {
      insertClient.run(
        c.id,
        c.display_name,
        c.tdata_path,
        c.exe_path,
        JSON.stringify(c.launch_args || []),
        c.proxy?.mode || 'system',
        c.proxy?.custom_url ?? null,
        c.auto_restart_client ? 1 : 0,
        data.baseTs,
      );
    }
    for (const a of data.accounts) {
      insertAccount.run(
        a.id,
        a.client_id,
        a.slot_index,
        a.user_id,
        a.dc_id,
        a.display_name,
        a.username,
        a.phone_masked,
        a.last_synced_at,
      );
    }
    for (const d of data.dialogs) {
      insertDialog.run(
        d.account_id,
        d.peer_id,
        d.title,
        d.title.toLowerCase(),
        d.username,
        d.username ? d.username.toLowerCase() : null,
        d.chat_type,
        JSON.stringify(d.folders || []),
        d.last_message_at,
        d.last_message_preview,
        d.unread_count,
        d.synced_at,
      );
      for (const f of d.folders || []) {
        insertFolder.run(d.account_id, d.peer_id, f);
      }
    }
    db.exec('COMMIT');
  } catch (err) {
    db.exec('ROLLBACK');
    throw err;
  }

  return db;
}

export function querySyntheticAppDb(db, filter = {}) {
  const clauses = ['1 = 1'];
  const params = [];

  if (Array.isArray(filter.account_ids) && filter.account_ids.length > 0) {
    clauses.push(`d.account_id IN (${filter.account_ids.map(() => '?').join(', ')})`);
    params.push(...filter.account_ids);
  }
  if (typeof filter.start_ts === 'number') {
    clauses.push('d.last_message_at >= ?');
    params.push(filter.start_ts);
  }
  if (typeof filter.end_ts === 'number') {
    clauses.push('d.last_message_at <= ?');
    params.push(filter.end_ts);
  }
  if (Array.isArray(filter.chat_types) && filter.chat_types.length > 0) {
    clauses.push(`d.chat_type IN (${filter.chat_types.map(() => '?').join(', ')})`);
    params.push(...filter.chat_types);
  }
  if (typeof filter.folder === 'string' && filter.folder.trim() !== '') {
    clauses.push(
      'EXISTS (SELECT 1 FROM dialog_folders df WHERE df.account_id = d.account_id AND df.peer_id = d.peer_id AND df.folder_name = ?)',
    );
    params.push(filter.folder.trim());
  }
  if (typeof filter.keyword === 'string' && filter.keyword.trim() !== '') {
    const kw = filter.keyword.trim();
    const lowerKw = kw.toLowerCase();
    clauses.push(
      "(instr(d.title_lower, ?) > 0 OR instr(COALESCE(d.username_lower, ''), ?) > 0 OR CAST(d.peer_id AS TEXT) = ?)",
    );
    params.push(lowerKw, lowerKw, kw);
  }

  const sql = `
    SELECT d.account_id, d.peer_id, d.title, d.username, d.chat_type,
           d.folders_json, d.last_message_at, d.last_message_preview,
           d.unread_count, d.synced_at
    FROM dialogs_cache d
    WHERE ${clauses.join(' AND ')}
    ORDER BY d.last_message_at DESC, d.peer_id ASC
  `;

  const rows = db.prepare(sql).all(...params);
  return rows.map((row) => ({
    account_id: row.account_id,
    peer_id: Number(row.peer_id),
    title: row.title,
    username: row.username ?? null,
    chat_type: row.chat_type,
    folders: JSON.parse(row.folders_json),
    last_message_at: Number(row.last_message_at),
    last_message_preview: row.last_message_preview,
    unread_count: Number(row.unread_count),
    synced_at: Number(row.synced_at),
  }));
}

const activeTempDirs = new Set();
let exitCleanupRegistered = false;

export function cleanupArtifactsIfEmpty() {
  if (!fs.existsSync(ARTIFACTS_DIR)) {
    return;
  }
  try {
    const entries = fs.readdirSync(ARTIFACTS_DIR);
    if (entries.length === 0) {
      fs.rmdirSync(ARTIFACTS_DIR);
    }
  } catch {
    // Best-effort cleanup
  }
}

function registerExitCleanup() {
  if (exitCleanupRegistered) {
    return;
  }
  exitCleanupRegistered = true;
  process.on('exit', () => {
    for (const dir of activeTempDirs) {
      try {
        fs.rmSync(dir, { recursive: true, force: true });
      } catch {
        // Best-effort cleanup
      }
    }
    cleanupArtifactsIfEmpty();
  });
}

export function createTempDir(prefix = 'e2e') {
  registerExitCleanup();
  fs.mkdirSync(ARTIFACTS_DIR, { recursive: true });
  const suffix = `${process.pid}-${crypto.randomBytes(4).toString('hex')}`;
  const dir = path.join(ARTIFACTS_DIR, `tmp-${prefix}-${suffix}`);
  assertNotRealTdataPath(dir);
  fs.mkdirSync(dir, { recursive: true });
  activeTempDirs.add(dir);
  return dir;
}

export function removeTempDir(dir) {
  activeTempDirs.delete(dir);
  if (dir && fs.existsSync(dir)) {
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  }
  cleanupArtifactsIfEmpty();
}

export async function withTempDir(prefix, fn) {
  const dir = createTempDir(prefix);
  try {
    return await fn(dir);
  } finally {
    removeTempDir(dir);
  }
}
