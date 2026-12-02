import path from 'node:path';
import {
  CHAT_TYPES,
  MEDIA_POLICIES,
  PROXY_MODES,
  assertR5Neutral,
} from './fixtures.mjs';

const ALLOWED_PASSCODE_STATE_KEYS = new Set(['passcode_locked', 'passcode_unlocked']);

function normalizeSecretKey(key) {
  return key
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/([A-Z]+)([A-Z][a-z])/g, '$1_$2')
    .replace(/[-\s]+/g, '_')
    .toLowerCase();
}

function isForbiddenSecretKey(key) {
  const norm = normalizeSecretKey(key);
  if (ALLOWED_PASSCODE_STATE_KEYS.has(norm)) {
    return false;
  }
  return (
    /^(?:auth|session|secret|private)_key(?:_|$)/.test(norm) ||
    /^passcode(?:_|$)/.test(norm) ||
    /^password(?:_|$)/.test(norm) ||
    /^(?:client_secret|secret|api_hash)$/.test(norm)
  );
}

const WINDOWS_RESERVED_BASENAMES = new Set([
  'CON',
  'PRN',
  'AUX',
  'NUL',
  'COM1',
  'COM2',
  'COM3',
  'COM4',
  'COM5',
  'COM6',
  'COM7',
  'COM8',
  'COM9',
  'LPT1',
  'LPT2',
  'LPT3',
  'LPT4',
  'LPT5',
  'LPT6',
  'LPT7',
  'LPT8',
  'LPT9',
]);

const WINDOWS_ILLEGAL_CHARS_RE = /[<>:"/\\|?*\x00-\x1f]/;

function assert(cond, msg) {
  if (!cond) {
    throw new Error(`Schema validation failed: ${msg}`);
  }
}

export function assertNoSecretFields(value, trail = 'root') {
  if (Array.isArray(value)) {
    value.forEach((item, idx) => assertNoSecretFields(item, `${trail}[${idx}]`));
    return true;
  }
  if (value && typeof value === 'object') {
    for (const [key, val] of Object.entries(value)) {
      if (isForbiddenSecretKey(key)) {
        throw new Error(`Forbidden secret field "${key}" found at ${trail}`);
      }
      assertNoSecretFields(val, `${trail}.${key}`);
    }
  }
  return true;
}

export function validateProxyConfig(obj) {
  assert(obj && typeof obj === 'object', 'ProxyConfig must be an object');
  assert(PROXY_MODES.includes(obj.mode), `Invalid ProxyMode: ${obj.mode}`);
  assert(
    obj.custom_url === null || typeof obj.custom_url === 'string',
    'ProxyConfig.custom_url must be string | null',
  );
  return true;
}

export function validateAccountSlot(obj) {
  assert(obj && typeof obj === 'object', 'AccountSlot must be an object');
  assertNoSecretFields(obj, 'AccountSlot');
  assert(typeof obj.id === 'string' && obj.id.length > 0, 'AccountSlot.id must be non-empty string');
  assert(
    typeof obj.client_id === 'string' && obj.client_id.length > 0,
    'AccountSlot.client_id must be non-empty string',
  );
  assert(Number.isInteger(obj.slot_index) && obj.slot_index >= 0, 'slot_index must be >= 0 int');
  assert(Number.isInteger(obj.user_id) && obj.user_id > 0, 'user_id must be > 0 int');
  assert(Number.isInteger(obj.dc_id) && obj.dc_id >= 1 && obj.dc_id <= 5, 'dc_id must be 1..5');
  assert(
    obj.display_name === null || typeof obj.display_name === 'string',
    'display_name must be string | null',
  );
  assert(obj.username === null || typeof obj.username === 'string', 'username must be string | null');
  assert(
    obj.phone_masked === null || typeof obj.phone_masked === 'string',
    'phone_masked must be string | null',
  );
  assert(
    obj.last_synced_at === null || Number.isInteger(obj.last_synced_at),
    'last_synced_at must be int | null',
  );
  return true;
}

export function validateClientWithAccounts(obj) {
  assert(obj && typeof obj === 'object', 'ClientWithAccounts must be an object');
  assertNoSecretFields(obj, 'ClientWithAccounts');
  assert(typeof obj.id === 'string' && obj.id.length > 0, 'client.id must be non-empty string');
  assert(typeof obj.display_name === 'string', 'client.display_name must be string');
  assert(typeof obj.tdata_path === 'string' && obj.tdata_path.length > 0, 'tdata_path required');
  assert(obj.exe_path === null || typeof obj.exe_path === 'string', 'exe_path must be string | null');
  assert(
    Array.isArray(obj.launch_args) && obj.launch_args.every((a) => typeof a === 'string'),
    'launch_args must be string[]',
  );
  validateProxyConfig(obj.proxy);
  assert(typeof obj.auto_restart_client === 'boolean', 'auto_restart_client must be boolean');
  assert(
    obj.running_pid === null || (Number.isInteger(obj.running_pid) && obj.running_pid > 0),
    'running_pid must be positive int | null',
  );
  assert(typeof obj.passcode_locked === 'boolean', 'passcode_locked must be boolean');
  assert(typeof obj.passcode_unlocked === 'boolean', 'passcode_unlocked must be boolean');
  assert(Array.isArray(obj.accounts), 'accounts must be an array');
  obj.accounts.forEach(validateAccountSlot);
  return true;
}

export function validateDialogItem(obj) {
  assert(obj && typeof obj === 'object', 'DialogItem must be an object');
  assert(typeof obj.account_id === 'string' && obj.account_id.length > 0, 'account_id required');
  assert(Number.isInteger(obj.peer_id), 'peer_id must be integer');
  assert(typeof obj.title === 'string', 'title must be string');
  assert(obj.username === null || typeof obj.username === 'string', 'username must be string | null');
  assert(CHAT_TYPES.includes(obj.chat_type), `Invalid chat_type: ${obj.chat_type}`);
  assert(
    Array.isArray(obj.folders) && obj.folders.every((f) => typeof f === 'string'),
    'folders must be string[]',
  );
  assert(Number.isInteger(obj.last_message_at) && obj.last_message_at >= 0, 'last_message_at >= 0');
  assert(typeof obj.last_message_preview === 'string', 'last_message_preview must be string');
  assert(Number.isInteger(obj.unread_count) && obj.unread_count >= 0, 'unread_count >= 0');
  assert(Number.isInteger(obj.synced_at) && obj.synced_at >= 0, 'synced_at >= 0');
  return true;
}

export function validateDialogQueryFilter(obj) {
  assert(obj && typeof obj === 'object', 'DialogQueryFilter must be an object');
  assert(
    Array.isArray(obj.account_ids) && obj.account_ids.every((s) => typeof s === 'string'),
    'account_ids must be string[]',
  );
  assert(
    obj.start_ts === null || Number.isInteger(obj.start_ts),
    'start_ts must be int | null',
  );
  assert(obj.end_ts === null || Number.isInteger(obj.end_ts), 'end_ts must be int | null');
  if (obj.start_ts !== null && obj.end_ts !== null) {
    assert(obj.start_ts <= obj.end_ts, 'start_ts must be <= end_ts');
  }
  assert(
    Array.isArray(obj.chat_types) && obj.chat_types.every((ct) => CHAT_TYPES.includes(ct)),
    'chat_types must be valid ChatType[]',
  );
  assert(obj.folder === null || typeof obj.folder === 'string', 'folder must be string | null');
  assert(obj.keyword === null || typeof obj.keyword === 'string', 'keyword must be string | null');
  return true;
}

export function validateExportTaskRequest(obj) {
  assert(obj && typeof obj === 'object', 'ExportTaskRequest must be an object');
  assert(Array.isArray(obj.targets) && obj.targets.length > 0, 'targets must be non-empty');
  for (const t of obj.targets) {
    assert(typeof t.account_id === 'string' && t.account_id.length > 0, 'target.account_id required');
    assert(Number.isInteger(t.peer_id), 'target.peer_id must be int');
  }
  assert(MEDIA_POLICIES.includes(obj.media_policy), `invalid media_policy: ${obj.media_policy}`);
  assert(
    Number.isInteger(obj.max_file_size_mb) && obj.max_file_size_mb >= 0,
    'max_file_size_mb >= 0',
  );
  assert(typeof obj.export_markdown === 'boolean', 'export_markdown must be boolean');
  assert(typeof obj.export_jsonl === 'boolean', 'export_jsonl must be boolean');
  assert(typeof obj.output_dir === 'string' && obj.output_dir.length > 0, 'output_dir required');
  assert(Number.isInteger(obj.timezone_offset_minutes), 'timezone_offset_minutes must be int');
  return true;
}

export function validateExportRunSummary(obj) {
  assert(obj && typeof obj === 'object', 'ExportRunSummary must be an object');
  assertNoSecretFields(obj, 'ExportRunSummary');
  assert(typeof obj.run_id === 'string' && obj.run_id.length > 0, 'run_id required');
  assert(Number.isInteger(obj.started_at) && obj.started_at >= 0, 'started_at >= 0');
  assert(
    Number.isInteger(obj.finished_at) && obj.finished_at >= obj.started_at,
    'finished_at >= started_at',
  );
  assert(typeof obj.output_dir === 'string' && obj.output_dir.length > 0, 'output_dir required');
  assert(Number.isInteger(obj.total_dialogs) && obj.total_dialogs >= 0, 'total_dialogs >= 0');
  assert(
    Number.isInteger(obj.exported_dialogs) && obj.exported_dialogs >= 0,
    'exported_dialogs >= 0',
  );
  assert(Number.isInteger(obj.failed_dialogs) && obj.failed_dialogs >= 0, 'failed_dialogs >= 0');
  assert(Number.isInteger(obj.total_messages) && obj.total_messages >= 0, 'total_messages >= 0');
  assert(Number.isInteger(obj.total_media) && obj.total_media >= 0, 'total_media >= 0');
  assert(typeof obj.status === 'string' && obj.status.length > 0, 'status required');
  assert(
    Array.isArray(obj.errors) && obj.errors.every((e) => typeof e === 'string'),
    'errors must be string[]',
  );
  return true;
}

export function validateSummaryJson(obj) {
  assert(obj && typeof obj === 'object', 'summary.json must be an object');
  assertNoSecretFields(obj, 'summary.json');
  assertR5Neutral(JSON.stringify(obj), 'summary.json');

  assert(obj.schema_version === 1, 'summary.schema_version must be 1');
  assert(typeof obj.run_id === 'string' && obj.run_id.length > 0, 'summary.run_id required');
  assert(
    ['completed', 'partial', 'failed', 'cancelled'].includes(obj.status),
    `invalid summary.status: ${obj.status}`,
  );
  assert(Number.isInteger(obj.started_at) && obj.started_at >= 0, 'summary.started_at >= 0');
  assert(
    Number.isInteger(obj.finished_at) && obj.finished_at >= obj.started_at,
    'summary.finished_at >= started_at',
  );
  assert(
    typeof obj.started_at_iso === 'string' && /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/.test(obj.started_at_iso),
    'summary.started_at_iso must be ISO string',
  );
  assert(
    typeof obj.finished_at_iso === 'string' && /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/.test(obj.finished_at_iso),
    'summary.finished_at_iso must be ISO string',
  );
  assert(
    Number.isInteger(obj.timezone_offset_minutes) &&
      obj.timezone_offset_minutes >= -1439 &&
      obj.timezone_offset_minutes <= 1439,
    'summary.timezone_offset_minutes must be in -1439..1439',
  );
  assert(
    typeof obj.timezone_label === 'string' && /^UTC[+-]\d{2}:\d{2}$/.test(obj.timezone_label),
    `invalid summary.timezone_label: ${obj.timezone_label}`,
  );

  assert(obj.export_window && typeof obj.export_window === 'object', 'summary.export_window required');
  assert(typeof obj.export_window.incremental === 'boolean', 'export_window.incremental must be boolean');
  assert(
    Number.isInteger(obj.export_window.timezone_offset_minutes),
    'export_window.timezone_offset_minutes must be int',
  );
  assert(
    typeof obj.export_window.timezone_label === 'string' &&
      /^UTC[+-]\d{2}:\d{2}$/.test(obj.export_window.timezone_label),
    'export_window.timezone_label must be UTC±HH:MM',
  );

  assert(MEDIA_POLICIES.includes(obj.media_policy), `invalid summary.media_policy: ${obj.media_policy}`);
  assert(
    Number.isInteger(obj.max_file_size_mb) && obj.max_file_size_mb >= 0,
    'summary.max_file_size_mb >= 0',
  );
  assert(typeof obj.export_markdown === 'boolean', 'summary.export_markdown must be boolean');
  assert(typeof obj.export_jsonl === 'boolean', 'summary.export_jsonl must be boolean');

  assert(Array.isArray(obj.accounts), 'summary.accounts must be an array');
  for (const acc of obj.accounts) {
    assert(acc && typeof acc === 'object', 'summary.accounts entry must be object');
    assert(typeof acc.account_id === 'string' && acc.account_id.length > 0, 'account_id required');
    assert(typeof acc.client_id === 'string' && acc.client_id.length > 0, 'client_id required');
    assert(Number.isInteger(acc.user_id) && acc.user_id > 0, 'account.user_id > 0 required');
  }

  assert(Array.isArray(obj.dialogs), 'summary.dialogs must be an array');
  for (const d of obj.dialogs) {
    assert(d && typeof d === 'object', 'summary.dialogs entry must be object');
    assert(typeof d.account_id === 'string' && d.account_id.length > 0, 'dialog.account_id required');
    assert(Number.isInteger(d.peer_id), 'dialog.peer_id must be int');
    assert(typeof d.title === 'string', 'dialog.title must be string');
    assert(CHAT_TYPES.includes(d.chat_type), `invalid dialog.chat_type: ${d.chat_type}`);
    assert(typeof d.rel_path === 'string', 'dialog.rel_path must be string');
    assert(typeof d.status === 'string' && d.status.length > 0, 'dialog.status required');
    assert(Number.isInteger(d.message_count) && d.message_count >= 0, 'dialog.message_count >= 0');
    assert(Number.isInteger(d.media_downloaded) && d.media_downloaded >= 0, 'dialog.media_downloaded >= 0');
    assert(Number.isInteger(d.media_skipped) && d.media_skipped >= 0, 'dialog.media_skipped >= 0');
    assert(Number.isInteger(d.media_failed) && d.media_failed >= 0, 'dialog.media_failed >= 0');
  }

  assert(obj.totals && typeof obj.totals === 'object', 'summary.totals required');
  for (const key of [
    'total_dialogs',
    'exported_dialogs',
    'failed_dialogs',
    'total_messages',
    'total_media_downloaded',
    'total_media_skipped',
    'total_media_failed',
  ]) {
    assert(Number.isInteger(obj.totals[key]) && obj.totals[key] >= 0, `totals.${key} >= 0`);
  }

  assert(
    Array.isArray(obj.errors) && obj.errors.every((e) => typeof e === 'string'),
    'summary.errors must be string[]',
  );
  return true;
}

export function validateManifestJson(obj) {
  assert(obj && typeof obj === 'object', 'manifest.json must be an object');
  assertNoSecretFields(obj, 'manifest.json');
  assertR5Neutral(JSON.stringify(obj), 'manifest.json');

  assert(obj.schema_version === 1, 'manifest.schema_version must be 1');
  assert(typeof obj.run_id === 'string' && obj.run_id.length > 0, 'manifest.run_id required');

  assert(obj.account && typeof obj.account === 'object', 'manifest.account required');
  assert(typeof obj.account.id === 'string' && obj.account.id.length > 0, 'manifest.account.id required');
  assert(
    typeof obj.account.client_id === 'string' && obj.account.client_id.length > 0,
    'manifest.account.client_id required',
  );
  assert(Number.isInteger(obj.account.user_id) && obj.account.user_id > 0, 'manifest.account.user_id > 0');

  assert(obj.dialog && typeof obj.dialog === 'object', 'manifest.dialog required');
  assert(Number.isInteger(obj.dialog.peer_id), 'manifest.dialog.peer_id must be int');
  assert(typeof obj.dialog.title === 'string' && obj.dialog.title.length > 0, 'manifest.dialog.title required');
  assert(CHAT_TYPES.includes(obj.dialog.chat_type), `invalid manifest.dialog.chat_type: ${obj.dialog.chat_type}`);
  assert(
    Array.isArray(obj.dialog.folders) && obj.dialog.folders.every((f) => typeof f === 'string'),
    'manifest.dialog.folders must be string[]',
  );

  assert(obj.export_window && typeof obj.export_window === 'object', 'manifest.export_window required');
  assert(typeof obj.export_window.incremental === 'boolean', 'manifest.export_window.incremental must be boolean');
  assert(
    Number.isInteger(obj.export_window.timezone_offset_minutes),
    'manifest.export_window.timezone_offset_minutes must be int',
  );
  assert(
    typeof obj.export_window.timezone_label === 'string' &&
      /^UTC[+-]\d{2}:\d{2}$/.test(obj.export_window.timezone_label),
    'manifest.export_window.timezone_label must be UTC±HH:MM',
  );

  assert(obj.stats && typeof obj.stats === 'object', 'manifest.stats required');
  for (const key of ['message_count', 'media_total', 'media_downloaded', 'media_skipped', 'media_failed']) {
    assert(Number.isInteger(obj.stats[key]) && obj.stats[key] >= 0, `manifest.stats.${key} >= 0`);
  }
  assert(
    obj.stats.watermark_before_msg_id === null || Number.isInteger(obj.stats.watermark_before_msg_id),
    'manifest.stats.watermark_before_msg_id must be int | null',
  );
  assert(
    obj.stats.watermark_after_msg_id === null || Number.isInteger(obj.stats.watermark_after_msg_id),
    'manifest.stats.watermark_after_msg_id must be int | null',
  );

  assert(obj.files && typeof obj.files === 'object', 'manifest.files required');
  assert(
    obj.files.markdown === null || typeof obj.files.markdown === 'string',
    'manifest.files.markdown must be string | null',
  );
  assert(
    obj.files.jsonl === null || typeof obj.files.jsonl === 'string',
    'manifest.files.jsonl must be string | null',
  );
  assert(
    typeof obj.files.media_dir === 'string' && obj.files.media_dir.length > 0,
    'manifest.files.media_dir required',
  );

  assert(
    obj.speakers && typeof obj.speakers === 'object' && !Array.isArray(obj.speakers),
    'manifest.speakers must be a plain object',
  );
  assert(Array.isArray(obj.attachments), 'manifest.attachments must be an array');
  for (const att of obj.attachments) {
    assert(att && typeof att === 'object', 'manifest.attachments entry must be object');
    assert(Number.isInteger(att.msg_id), 'attachment.msg_id must be int');
    assert(
      Number.isInteger(att.attachment_index) && att.attachment_index >= 0,
      'attachment.attachment_index >= 0',
    );
    assert(typeof att.kind === 'string' && att.kind.length > 0, 'attachment.kind required');
    assert(
      ['downloaded', 'skipped', 'failed', 'metadata_only'].includes(att.status),
      `invalid attachment.status: ${att.status}`,
    );
  }
  return true;
}

export function validateMessagesJsonl(text) {
  assert(typeof text === 'string', 'messages.jsonl must be a string');
  assertR5Neutral(text, 'messages.jsonl');
  const lines = text
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
  assert(lines.length > 0, 'messages.jsonl must contain at least 1 message line');
  for (let i = 0; i < lines.length; i += 1) {
    let row;
    try {
      row = JSON.parse(lines[i]);
    } catch (err) {
      throw new Error(`Invalid JSON on messages.jsonl line ${i + 1}: ${err.message}`);
    }
    assertNoSecretFields(row, `messages.jsonl[${i + 1}]`);
    assert(Number.isInteger(row.msg_id) && row.msg_id > 0, `line ${i + 1}: msg_id > 0 required`);
    assert(Number.isInteger(row.timestamp) && row.timestamp >= 0, `line ${i + 1}: timestamp >= 0 required`);
    assert(
      typeof row.datetime === 'string' && /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/.test(row.datetime),
      `line ${i + 1}: datetime ISO string required`,
    );
    assert(
      row.sender_id === null || Number.isInteger(row.sender_id),
      `line ${i + 1}: sender_id must be int | null`,
    );
    assert(
      row.sender_name === null || typeof row.sender_name === 'string',
      `line ${i + 1}: sender_name must be string | null`,
    );
    assert(
      row.sender_username === null || typeof row.sender_username === 'string',
      `line ${i + 1}: sender_username must be string | null`,
    );
    assert(typeof row.text === 'string', `line ${i + 1}: text must be string`);
    assert(typeof row.is_service === 'boolean', `line ${i + 1}: is_service must be boolean`);
    assert(Array.isArray(row.attachments), `line ${i + 1}: attachments must be array`);
    if (!row.is_service) {
      assert(
        row.sender_name !== null || row.sender_username !== null || row.sender_id !== null,
        `line ${i + 1}: non-service message must resolve sender_name, sender_username, or sender_id`,
      );
    }
  }
  return true;
}

export function validateChatMarkdown(text) {
  assert(typeof text === 'string' && text.trim().length > 0, 'chat.md must be non-empty');
  assertR5Neutral(text, 'chat.md');
  assert(/^#\s+\S/m.test(text), 'chat.md must contain a level-1 Markdown heading (# ...)');
  assert(
    /\d{4}-\d{2}-\d{2}[T\s]\d{2}:\d{2}/.test(text),
    'chat.md must contain formatted message timestamps',
  );
  return true;
}

export function validateWindowsSafePath(relPath, baseDir = '') {
  if (typeof relPath !== 'string' || relPath.trim() === '') {
    return { valid: false, reason: 'Path is empty' };
  }
  if (/^[A-Za-z]:/.test(relPath) || relPath.startsWith('\\') || relPath.startsWith('/')) {
    return { valid: false, reason: 'Relative path cannot be rooted or have drive letter' };
  }

  const segments = relPath.split(/[\\/]/);
  for (const seg of segments) {
    if (seg === '' || seg === '.' || seg === '..') {
      return { valid: false, reason: `Invalid or empty path segment: "${seg}"` };
    }
    if (WINDOWS_ILLEGAL_CHARS_RE.test(seg)) {
      return { valid: false, reason: `Illegal Windows character in segment: "${seg}"` };
    }
    if (seg.endsWith('.') || seg.endsWith(' ')) {
      return { valid: false, reason: `Segment has trailing dot or space: "${seg}"` };
    }
    const dotIdx = seg.indexOf('.');
    const rawBase = dotIdx === -1 ? seg : seg.slice(0, dotIdx);
    const baseName = rawBase.replace(/[. ]+$/, '').toUpperCase();
    if (WINDOWS_RESERVED_BASENAMES.has(baseName)) {
      return { valid: false, reason: `Windows reserved device name in segment: "${seg}"` };
    }
  }

  const combined = baseDir
    ? path.win32.join(baseDir, ...segments)
    : path.win32.join(...segments);
  if (combined.length >= 260) {
    return { valid: false, reason: `Path exceeds MAX_PATH (${combined.length} >= 260, max 259 chars)` };
  }

  return { valid: true, normalized: combined };
}
