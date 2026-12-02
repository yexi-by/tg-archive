import { generateSyntheticDialogs } from './fixtures.mjs';

export function buildTauriMockState(overrides = {}) {
  const base = generateSyntheticDialogs(overrides.dialogCount ?? 5000);
  return {
    clients: overrides.clients ?? base.clients,
    dialogs: overrides.dialogs ?? base.dialogs,
    passcodes: overrides.passcodes ?? {},
    exportHistory: overrides.exportHistory ?? [],
    scanRoots: overrides.scanRoots ?? [],
    cancelRequested: false,
    exportActive: false,
  };
}

export function createTauriMockInitScript(initialState = {}) {
  const state = buildTauriMockState(initialState);
  const serialized = JSON.stringify(state);

  return `(() => {
    const state = ${serialized};
    const callbacks = new Map();
    const channelSeqs = new Map();
    let nextCbId = 1;
    window.__TAURI_MOCK_CALLS__ = [];

    function dispatchChannel(channelRef, message) {
      let cbId = null;
      if (typeof channelRef === 'string' && channelRef.startsWith('__CHANNEL__:')) {
        cbId = Number(channelRef.slice('__CHANNEL__:'.length));
      } else if (channelRef && typeof channelRef === 'object' && Number.isInteger(channelRef.id)) {
        cbId = channelRef.id;
      }
      if (cbId !== null && callbacks.has(cbId)) {
        const cb = callbacks.get(cbId);
        const seq = channelSeqs.get(cbId) ?? 0;
        channelSeqs.set(cbId, seq + 1);
        cb({ message, index: seq });
      }
    }

    function validateMockTsRange(startTs, endTs) {
      if (startTs !== null && startTs !== undefined && !Number.isInteger(startTs)) {
        throw { code: 'serialization_error', message: '数据序列化失败', detail: 'invalid type: expected i64 for start_ts', retryable: false };
      }
      if (endTs !== null && endTs !== undefined && !Number.isInteger(endTs)) {
        throw { code: 'serialization_error', message: '数据序列化失败', detail: 'invalid type: expected i64 for end_ts', retryable: false };
      }
      if (typeof startTs === 'number' && typeof endTs === 'number' && startTs > endTs) {
        throw { code: 'invalid_input', message: '输入参数无效', detail: 'start_ts cannot exceed end_ts', retryable: false };
      }
    }

    function filterDialogs(filter = {}) {
      validateMockTsRange(filter.start_ts, filter.end_ts);
      const accountSet = Array.isArray(filter.account_ids) && filter.account_ids.length > 0
        ? new Set(filter.account_ids)
        : null;
      const chatTypeSet = Array.isArray(filter.chat_types) && filter.chat_types.length > 0
        ? new Set(filter.chat_types)
        : null;
      const startTs = typeof filter.start_ts === 'number' ? filter.start_ts : null;
      const endTs = typeof filter.end_ts === 'number' ? filter.end_ts : null;
      const folder = typeof filter.folder === 'string' && filter.folder.trim() !== ''
        ? filter.folder.trim()
        : null;
      const kw = typeof filter.keyword === 'string' && filter.keyword.trim() !== ''
        ? filter.keyword.trim().toLowerCase()
        : null;

      return state.dialogs
        .filter((d) => {
          if (accountSet && !accountSet.has(d.account_id)) return false;
          if (startTs !== null && d.last_message_at < startTs) return false;
          if (endTs !== null && d.last_message_at > endTs) return false;
          if (chatTypeSet && !chatTypeSet.has(d.chat_type)) return false;
          if (folder && (!Array.isArray(d.folders) || !d.folders.includes(folder))) return false;
          if (kw) {
            const titleMatch = d.title.toLowerCase().includes(kw);
            const userMatch = d.username ? d.username.toLowerCase().includes(kw) : false;
            const peerMatch = String(d.peer_id) === kw;
            if (!titleMatch && !userMatch && !peerMatch) return false;
          }
          return true;
        })
        .sort((a, b) => (b.last_message_at - a.last_message_at) || (a.peer_id - b.peer_id));
    }

    function parseNonzeroPort(portStr) {
      const t = String(portStr ?? '').trim();
      if (!/^\\d+$/.test(t)) return false;
      const port = Number(t);
      return Number.isInteger(port) && port >= 1 && port <= 65535;
    }

    function isValidIpv6Literal(ip) {
      if (!ip || ip.includes('%') || /\\s/.test(ip) || !ip.includes(':')) {
        return false;
      }
      try {
        const u = new URL('http://[' + ip + ']');
        return u.hostname.startsWith('[') && u.hostname.endsWith(']');
      } catch {
        return false;
      }
    }

    function parseMockHostPort(rawHostPort) {
      const t = String(rawHostPort ?? '').trim();
      if (!t) return false;
      if (t.startsWith('[')) {
        const closeIdx = t.indexOf(']');
        if (closeIdx === -1) return false;
        const ipv6Raw = t.slice(1, closeIdx);
        const rest = t.slice(closeIdx + 1);
        if (!rest.startsWith(':')) return false;
        if (!isValidIpv6Literal(ipv6Raw)) return false;
        return parseNonzeroPort(rest.slice(1));
      }
      const colonIdx = t.lastIndexOf(':');
      if (colonIdx === -1) return false;
      const host = t.slice(0, colonIdx).trim();
      const portStr = t.slice(colonIdx + 1);
      if (
        !host ||
        host.includes(':') ||
        host.includes('=') ||
        /\\s/.test(host) ||
        /[\\/\\\\@\\r\\n\\0]/.test(host)
      ) {
        return false;
      }
      return parseNonzeroPort(portStr);
    }

    function validateMockProxyUrl(raw) {
      const trimmed = typeof raw === 'string' ? raw.trim() : '';
      if (!trimmed || /[\\r\\n\\0]/.test(trimmed)) {
        return false;
      }
      const sepIdx = trimmed.indexOf('://');
      if (sepIdx === -1) {
        if (trimmed.includes('/') || trimmed.includes('?') || trimmed.includes('#')) {
          return false;
        }
        return parseMockHostPort(trimmed);
      }
      const scheme = trimmed.slice(0, sepIdx).trim().toLowerCase();
      const rest = trimmed.slice(sepIdx + 3);
      if (!['socks5', 'socks', 'http', 'https'].includes(scheme)) {
        return false;
      }
      if (rest.includes('?') || rest.includes('#')) {
        return false;
      }
      const slashIdx = rest.indexOf('/');
      let authority = rest;
      if (slashIdx !== -1) {
        if (rest.slice(slashIdx) !== '/') {
          return false;
        }
        authority = rest.slice(0, slashIdx);
      }
      if (!authority) {
        return false;
      }
      const atIdx = authority.lastIndexOf('@');
      let hostPort = authority;
      if (atIdx !== -1) {
        const userinfo = authority.slice(0, atIdx);
        hostPort = authority.slice(atIdx + 1);
        const colonIdx = userinfo.indexOf(':');
        const rawUser = colonIdx !== -1 ? userinfo.slice(0, colonIdx) : userinfo;
        const rawPass = colonIdx !== -1 ? userinfo.slice(colonIdx + 1) : null;
        let decodedUser = '';
        let decodedPass = null;
        try {
          decodedUser = decodeURIComponent(rawUser);
          decodedPass = rawPass !== null ? decodeURIComponent(rawPass) : null;
        } catch {
          return false;
        }
        if (/[\\r\\n\\0]/.test(decodedUser) || (decodedPass !== null && /[\\r\\n\\0]/.test(decodedPass))) {
          return false;
        }
        if ((scheme === 'socks5' || scheme === 'socks') && decodedUser === '' && decodedPass !== null) {
          return false;
        }
      }
      return parseMockHostPort(hostPort);
    }

    function redactMockProxyUrl(raw) {
      if (typeof raw !== 'string') return null;
      const trimmed = raw.trim();
      if (!trimmed) return null;
      const sepIdx = trimmed.indexOf('://');
      if (sepIdx === -1) return trimmed;
      const scheme = trimmed.slice(0, sepIdx);
      const rest = trimmed.slice(sepIdx + 3);
      const authEndMatch = rest.search(/[/?#]/);
      const authEnd = authEndMatch === -1 ? rest.length : authEndMatch;
      const authority = rest.slice(0, authEnd);
      const suffix = rest.slice(authEnd);
      const atIdx = authority.lastIndexOf('@');
      if (atIdx === -1) return trimmed;
      return scheme + '://***@' + authority.slice(atIdx + 1) + suffix;
    }

    function requireCamelKey(args, camelKey, snakeKey) {
      if (Object.prototype.hasOwnProperty.call(args, snakeKey) && !Object.prototype.hasOwnProperty.call(args, camelKey)) {
        throw {
          code: 'serialization_error',
          message: '数据序列化失败',
          detail: 'invalid IPC argument casing: expected camelCase "' + camelKey + '" instead of "' + snakeKey + '"',
          retryable: false,
        };
      }
      return args[camelKey];
    }

    window.isTauri = true;

    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener() {},
    };

    window.__TAURI_INTERNALS__ = {
      metadata: {
        currentWindow: { label: 'main' },
        currentWebview: { label: 'main' },
      },
      convertFileSrc(filePath, protocol = 'asset') {
        return protocol + '://localhost/' + encodeURIComponent(filePath);
      },
      transformCallback(callback, once = false) {
        const id = nextCbId++;
        const wrapper = (data) => {
          if (once) {
            callbacks.delete(id);
            channelSeqs.delete(id);
            delete window['_' + id];
          }
          return callback(data);
        };
        callbacks.set(id, wrapper);
        window['_' + id] = wrapper;
        return id;
      },
      unregisterCallback(id) {
        callbacks.delete(id);
        channelSeqs.delete(id);
        delete window['_' + id];
      },
      async invoke(cmd, args = {}) {
        window.__TAURI_MOCK_CALLS__.push({ cmd, args });

        switch (cmd) {
          case 'scan_local_clients':
            return structuredClone(state.clients);

          case 'add_scan_root': {
            const p = String(args.path ?? '').trim();
            if (!p || p.includes('\\0')) {
              throw { code: 'invalid_input', message: '输入参数无效', detail: 'invalid path', retryable: false };
            }
            const norm = p.replace(/[\\\\/]+$/, '') || p;
            if (!state.scanRoots.some((r) => (r.replace(/[\\\\/]+$/, '') || r).toLowerCase() === norm.toLowerCase())) {
              state.scanRoots.push(p);
            }
            return structuredClone(state.clients);
          }

          case 'update_client_settings': {
            const clientId = requireCamelKey(args, 'clientId', 'client_id');
            const client = state.clients.find((c) => c.id === clientId);
            if (!client) {
              throw { code: 'not_found', message: '未找到目标记录或路径', detail: 'client not found', retryable: false };
            }
            const nextName = requireCamelKey(args, 'displayName', 'display_name');
            if (nextName !== undefined) {
              const trimmedName = String(nextName).trim();
              if (!trimmedName) {
                throw { code: 'invalid_input', message: '输入参数无效', detail: 'empty display_name', retryable: false };
              }
              client.display_name = trimmedName;
            }
            if (args.proxy !== undefined) {
              const p = args.proxy;
              if (!p || typeof p !== 'object' || !['system', 'direct', 'custom'].includes(p.mode)) {
                throw { code: 'proxy_config_error', message: '代理配置无效或连接失败', detail: 'invalid proxy mode', retryable: true };
              }
              let customUrl = p.custom_url ?? null;
              if (p.mode === 'custom') {
                const rawUrl = typeof customUrl === 'string' ? customUrl.trim() : '';
                if (!validateMockProxyUrl(rawUrl)) {
                  throw { code: 'proxy_config_error', message: '代理配置无效或连接失败', detail: 'invalid custom_url', retryable: true };
                }
                customUrl = redactMockProxyUrl(rawUrl);
              } else {
                customUrl = typeof customUrl === 'string' ? (redactMockProxyUrl(customUrl) || null) : null;
              }
              client.proxy = { mode: p.mode, custom_url: customUrl };
            }
            const autoRestart = requireCamelKey(args, 'autoRestartClient', 'auto_restart_client');
            client.auto_restart_client = autoRestart ?? client.auto_restart_client;
            return structuredClone(client);
          }

          case 'unlock_client_passcode': {
            const clientId = requireCamelKey(args, 'clientId', 'client_id');
            const passcode = String(args.passcode ?? '');
            const client = state.clients.find((c) => c.id === clientId);
            if (!client) {
              throw { code: 'not_found', message: '未找到目标记录或路径', detail: 'client not found', retryable: false };
            }
            if (client.passcode_locked) {
              const expected = state.passcodes[clientId];
              if (!passcode || typeof expected !== 'string' || passcode !== expected) {
                throw { code: 'invalid_passcode', message: '本地密码不正确，请重新输入', detail: 'client_id=' + clientId, retryable: true };
              }
            }
            client.passcode_unlocked = true;
            return structuredClone(client);
          }

          case 'lock_client_passcode': {
            const clientId = requireCamelKey(args, 'clientId', 'client_id');
            const client = state.clients.find((c) => c.id === clientId);
            if (client) {
              client.passcode_unlocked = false;
            }
            return null;
          }

          case 'sync_active_dialogs': {
            const req = args.req;
            const ch = requireCamelKey(args, 'onProgress', 'on_progress');
            const client = state.clients.find((c) => c.id === req.client_id);
            if (!client) {
              throw { code: 'not_found', message: '未找到目标记录或路径', detail: 'client not found', retryable: false };
            }
            if (client.passcode_locked && !client.passcode_unlocked) {
              throw { code: 'passcode_required', message: '该客户端已启用本地密码，请先解锁', detail: 'client_id=' + client.id, retryable: true };
            }
            validateMockTsRange(req.start_ts, req.end_ts);
            const clientAccIds = new Set(client.accounts.map((a) => a.id));
            const accIds = Array.isArray(req.account_ids) && req.account_ids.length > 0
              ? req.account_ids.filter((id) => clientAccIds.has(id))
              : client.accounts.map((a) => a.id);
            dispatchChannel(ch, { event: 'started', client_id: req.client_id, total_accounts: accIds.length });
            const matched = accIds.length === 0
              ? []
              : filterDialogs({
                  account_ids: accIds,
                  start_ts: req.start_ts ?? null,
                  end_ts: req.end_ts ?? null,
                  chat_types: req.chat_types ?? [],
                });
            for (const accId of accIds) {
              const accObj = client.accounts.find((a) => a.id === accId);
              dispatchChannel(ch, { event: 'account_started', account_id: accId, display_name: accObj?.display_name ?? accId });
              const count = matched.filter((d) => d.account_id === accId).length;
              dispatchChannel(ch, { event: 'fetching_dialogs', account_id: accId, scanned_count: count, matched_count: count });
              dispatchChannel(ch, { event: 'account_completed', account_id: accId, dialog_count: count });
            }
            dispatchChannel(ch, { event: 'finished', client_id: req.client_id, total_dialogs: matched.length });
            return matched;
          }

          case 'query_cached_dialogs':
            return filterDialogs(args.filter || args);

          case 'start_export_task': {
            state.exportActive = true;
            state.cancelRequested = false;
            try {
              const req = args.req;
              const ch = requireCamelKey(args, 'onProgress', 'on_progress');
              if (!Number.isInteger(req.max_file_size_mb) || req.max_file_size_mb < 0 || req.max_file_size_mb > 0xffffffff) {
                throw {
                  code: 'serialization_error',
                  message: '数据序列化失败',
                  detail: 'invalid type: expected u32 for max_file_size_mb',
                  retryable: false,
                };
              }
              if (!Number.isInteger(req.timezone_offset_minutes)) {
                throw {
                  code: 'serialization_error',
                  message: '数据序列化失败',
                  detail: 'invalid type: expected i32 for timezone_offset_minutes',
                  retryable: false,
                };
              }
              if (req.timezone_offset_minutes < -1439 || req.timezone_offset_minutes > 1439) {
                throw {
                  code: 'invalid_input',
                  message: '输入参数无效',
                  detail: 'timezone_offset_minutes must be within -1439..=1439',
                  retryable: false,
                };
              }
              validateMockTsRange(req.start_ts, req.end_ts);
              const targets = Array.isArray(req.targets) ? req.targets : [];
              for (const target of targets) {
                if (!target || typeof target.account_id !== 'string' || !target.account_id.length || !Number.isInteger(target.peer_id)) {
                  throw {
                    code: 'serialization_error',
                    message: '数据序列化失败',
                    detail: 'invalid target: expected account_id string and i64 peer_id',
                    retryable: false,
                  };
                }
              }
              const runId = 'run_' + Date.now();
              const startedAt = Math.floor(Date.now() / 1000);
              dispatchChannel(ch, { event: 'run_started', run_id: runId, total_dialogs: targets.length });
              let exported = 0;
              let cancelled = false;
              for (let i = 0; i < targets.length; i += 1) {
                await new Promise((r) => setTimeout(r, 10));
                if (state.cancelRequested) {
                  cancelled = true;
                  dispatchChannel(ch, { event: 'cancelling', run_id: runId });
                  break;
                }
                const t = targets[i];
                dispatchChannel(ch, {
                  event: 'dialog_started',
                  run_id: runId,
                  account_id: t.account_id,
                  peer_id: t.peer_id,
                  title: 'Dialog ' + t.peer_id,
                  index: i + 1,
                  total_dialogs: targets.length,
                });
                await new Promise((r) => setTimeout(r, 10));
                if (state.cancelRequested) {
                  cancelled = true;
                  dispatchChannel(ch, { event: 'cancelling', run_id: runId });
                  break;
                }
                dispatchChannel(ch, {
                  event: 'dialog_completed',
                  run_id: runId,
                  account_id: t.account_id,
                  peer_id: t.peer_id,
                  exported_messages: 10,
                  exported_media: 2,
                });
                exported += 1;
              }
              const summary = {
                run_id: runId,
                started_at: startedAt,
                finished_at: Math.floor(Date.now() / 1000),
                output_dir: req.output_dir || 'exports/mock',
                total_dialogs: targets.length,
                exported_dialogs: exported,
                failed_dialogs: 0,
                total_messages: exported * 10,
                total_media: exported * 2,
                status: cancelled ? 'cancelled' : 'completed',
                errors: [],
              };
              state.exportHistory.unshift(summary);
              dispatchChannel(ch, { event: 'run_finished', summary });
              if (cancelled) {
                throw { code: 'cancelled', message: '操作已取消', detail: null, retryable: true };
              }
              return summary;
            } finally {
              state.exportActive = false;
              state.cancelRequested = false;
            }
          }

          case 'cancel_active_task':
            if (state.exportActive) {
              state.cancelRequested = true;
            }
            return null;

          case 'get_export_history':
            return structuredClone(state.exportHistory);

          case 'open_path_in_explorer': {
            const p = String(args.path ?? '').trim();
            if (!p || p.includes('\\0')) {
              throw { code: 'invalid_input', message: '输入参数无效', detail: 'empty path', retryable: false };
            }
            return null;
          }

          default:
            throw { code: 'internal_error', message: '发生内部错误', detail: 'Unknown command: ' + cmd, retryable: false };
        }
      },
    };
  })();`;
}

export async function injectTauriMock(page, initialState = {}) {
  await page.addInitScript({ content: createTauriMockInitScript(initialState) });
}
