import { execFileSync, spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const RUST_HARNESS_DIR = path.resolve(__dirname, '..', 'rust_harness');

function parseStrictPort(portStr, trimmed) {
  if (!/^\d+$/.test(portStr)) {
    throw new Error(`invalid port in authority: ${trimmed}`);
  }
  const port = Number(portStr);
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    throw new Error(`invalid port in authority: ${trimmed}`);
  }
  return port;
}

function parseHostPort(authority) {
  if (typeof authority !== 'string' || authority.trim() === '') {
    throw new Error('empty CONNECT authority');
  }
  const trimmed = authority.trim();
  if (trimmed.startsWith('[')) {
    const closeIdx = trimmed.indexOf(']');
    if (closeIdx === -1) {
      throw new Error(`invalid IPv6 authority: ${trimmed}`);
    }
    const host = trimmed.slice(1, closeIdx);
    if (!host || /\s/.test(host)) {
      throw new Error(`invalid host in authority: ${trimmed}`);
    }
    const portPart = trimmed.slice(closeIdx + 1);
    if (!portPart.startsWith(':')) {
      throw new Error(`missing port in authority: ${trimmed}`);
    }
    const port = parseStrictPort(portPart.slice(1), trimmed);
    return { host, port };
  }
  const lastColon = trimmed.lastIndexOf(':');
  if (lastColon <= 0) {
    throw new Error(`invalid host:port authority: ${trimmed}`);
  }
  const host = trimmed.slice(0, lastColon);
  if (!host || /\s/.test(host) || host.includes(':')) {
    throw new Error(`invalid host in authority: ${trimmed}`);
  }
  const port = parseStrictPort(trimmed.slice(lastColon + 1), trimmed);
  return { host, port };
}

export async function startEchoServer(host = '127.0.0.1') {
  const sockets = new Set();
  const server = net.createServer((socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
    socket.on('error', () => {});
    socket.pipe(socket);
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, host, resolve);
  });

  const addr = server.address();
  return {
    host,
    port: addr.port,
    address: host.includes(':') ? `[${host}]:${addr.port}` : `${host}:${addr.port}`,
    async close() {
      for (const s of sockets) {
        s.destroy();
      }
      sockets.clear();
      await new Promise((resolve) => server.close(() => resolve()));
    },
  };
}

export async function startHttpConnectProxy({ requireAuth = null } = {}) {
  const activeSockets = new Set();
  const stats = {
    requests: [],
    rejectedAuth: 0,
  };

  const server = http.createServer((_req, res) => {
    res.writeHead(405, { 'Content-Type': 'text/plain' });
    res.end('CONNECT method required');
  });

  server.on('connect', (req, clientSocket, head) => {
    activeSockets.add(clientSocket);
    clientSocket.on('close', () => activeSockets.delete(clientSocket));
    clientSocket.on('error', () => {});

    let authorized = true;
    if (requireAuth && requireAuth.username !== undefined) {
      const expected = Buffer.from(
        `${requireAuth.username}:${requireAuth.password ?? ''}`,
        'utf8',
      ).toString('base64');
      const header = req.headers['proxy-authorization'] || '';
      authorized = header === `Basic ${expected}`;
      if (!authorized) {
        stats.rejectedAuth += 1;
        stats.requests.push({
          host: req.url || '',
          port: null,
          authorized: false,
          timestamp: Date.now(),
        });
        clientSocket.write(
          'HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm="e2e-test"\r\nConnection: close\r\n\r\n',
        );
        clientSocket.destroy();
        return;
      }
    }

    let target;
    try {
      target = parseHostPort(req.url || '');
    } catch {
      clientSocket.write('HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n');
      clientSocket.destroy();
      return;
    }

    stats.requests.push({
      host: target.host,
      port: target.port,
      authorized,
      timestamp: Date.now(),
    });

    const upstream = net.connect(target.port, target.host, () => {
      clientSocket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
      if (head && head.length > 0) {
        upstream.write(head);
      }
      upstream.pipe(clientSocket);
      clientSocket.pipe(upstream);
    });

    activeSockets.add(upstream);
    upstream.on('close', () => {
      activeSockets.delete(upstream);
      if (!clientSocket.destroyed) {
        clientSocket.destroy();
      }
    });
    upstream.on('error', () => {
      if (!clientSocket.destroyed) {
        clientSocket.write('HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n');
        clientSocket.destroy();
      }
    });
    clientSocket.on('error', () => {
      if (!upstream.destroyed) {
        upstream.destroy();
      }
    });
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });

  const addr = server.address();
  return {
    host: '127.0.0.1',
    port: addr.port,
    url: `http://127.0.0.1:${addr.port}`,
    stats,
    async close() {
      for (const s of activeSockets) {
        s.destroy();
      }
      activeSockets.clear();
      await new Promise((resolve) => server.close(() => resolve()));
    },
  };
}

export async function startSocks5Proxy({ requireAuth = null } = {}) {
  const activeSockets = new Set();
  const stats = {
    connections: [],
    rejectedAuth: 0,
  };

  const server = net.createServer((clientSocket) => {
    activeSockets.add(clientSocket);
    clientSocket.on('close', () => activeSockets.delete(clientSocket));
    clientSocket.on('error', () => {});

    let stage = 'greeting';
    let buffer = Buffer.alloc(0);
    let authorized = !requireAuth;
    let onData = null;

    const failAndClose = (replyBytes) => {
      if (onData) {
        clientSocket.removeListener('data', onData);
      }
      buffer = Buffer.alloc(0);
      if (replyBytes) {
        clientSocket.write(Buffer.from(replyBytes));
      }
      clientSocket.end();
    };

    const handleBuffer = () => {
      while (buffer.length > 0) {
        if (stage === 'greeting') {
          if (buffer.length < 2) {
            return;
          }
          const ver = buffer[0];
          const nMethods = buffer[1];
          if (ver !== 0x05 || nMethods < 1) {
            failAndClose([0x05, 0xff]);
            return;
          }
          if (buffer.length < 2 + nMethods) {
            return;
          }
          const methods = buffer.subarray(2, 2 + nMethods);
          buffer = buffer.subarray(2 + nMethods);

          if (requireAuth) {
            if (methods.includes(0x02)) {
              clientSocket.write(Buffer.from([0x05, 0x02]));
              stage = 'auth';
              continue;
            }
            failAndClose([0x05, 0xff]);
            return;
          }
          if (methods.includes(0x00)) {
            clientSocket.write(Buffer.from([0x05, 0x00]));
            stage = 'request';
            continue;
          }
          failAndClose([0x05, 0xff]);
          return;
        }

        if (stage === 'auth') {
          if (buffer.length < 2) {
            return;
          }
          const subVer = buffer[0];
          if (subVer !== 0x01) {
            stats.rejectedAuth += 1;
            failAndClose([0x01, 0x01]);
            return;
          }
          const ulen = buffer[1];
          if (buffer.length < 2 + ulen + 1) {
            return;
          }
          const plen = buffer[2 + ulen];
          const totalLen = 2 + ulen + 1 + plen;
          if (buffer.length < totalLen) {
            return;
          }
          const user = buffer.subarray(2, 2 + ulen).toString('utf8');
          const pass = buffer.subarray(3 + ulen, totalLen).toString('utf8');
          buffer = buffer.subarray(totalLen);

          if (
            user === String(requireAuth.username ?? '') &&
            pass === String(requireAuth.password ?? '')
          ) {
            authorized = true;
            clientSocket.write(Buffer.from([0x01, 0x00]));
            stage = 'request';
            continue;
          }
          stats.rejectedAuth += 1;
          failAndClose([0x01, 0x01]);
          return;
        }

        if (stage === 'request') {
          if (buffer.length < 4) {
            return;
          }
          const ver = buffer[0];
          const cmd = buffer[1];
          const atyp = buffer[3];
          if (ver !== 0x05 || cmd !== 0x01) {
            failAndClose([0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
            return;
          }

          let host = '';
          let headerLen = 0;
          if (atyp === 0x01) {
            headerLen = 4 + 4 + 2;
            if (buffer.length < headerLen) {
              return;
            }
            host = `${buffer[4]}.${buffer[5]}.${buffer[6]}.${buffer[7]}`;
          } else if (atyp === 0x03) {
            if (buffer.length < 5) {
              return;
            }
            const dlen = buffer[4];
            headerLen = 4 + 1 + dlen + 2;
            if (buffer.length < headerLen) {
              return;
            }
            host = buffer.subarray(5, 5 + dlen).toString('utf8');
          } else if (atyp === 0x04) {
            headerLen = 4 + 16 + 2;
            if (buffer.length < headerLen) {
              return;
            }
            const parts = [];
            for (let i = 0; i < 16; i += 2) {
              parts.push(buffer.readUInt16BE(4 + i).toString(16));
            }
            host = parts.join(':');
          } else {
            failAndClose([0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
            return;
          }

          const port = buffer.readUInt16BE(headerLen - 2);
          const trailing = buffer.subarray(headerLen);
          buffer = Buffer.alloc(0);
          stage = 'relay';
          clientSocket.removeListener('data', onData);

          stats.connections.push({
            host,
            port,
            atyp,
            authorized,
            timestamp: Date.now(),
          });

          const upstream = net.connect(port, host, () => {
            const pHi = (port >> 8) & 0xff;
            const pLo = port & 0xff;
            clientSocket.write(Buffer.from([0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, pHi, pLo]));
            if (trailing.length > 0) {
              upstream.write(trailing);
            }
            upstream.pipe(clientSocket);
            clientSocket.pipe(upstream);
          });

          activeSockets.add(upstream);
          upstream.on('close', () => {
            activeSockets.delete(upstream);
            if (!clientSocket.destroyed) {
              clientSocket.destroy();
            }
          });
          upstream.on('error', () => {
            if (!clientSocket.destroyed) {
              clientSocket.write(Buffer.from([0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]));
              clientSocket.destroy();
            }
          });
          clientSocket.on('error', () => {
            if (!upstream.destroyed) {
              upstream.destroy();
            }
          });
          return;
        }
      }
    };

    onData = (chunk) => {
      buffer = Buffer.concat([buffer, chunk]);
      handleBuffer();
    };

    clientSocket.on('data', onData);
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });

  const addr = server.address();
  return {
    host: '127.0.0.1',
    port: addr.port,
    url: `socks5://127.0.0.1:${addr.port}`,
    stats,
    async close() {
      for (const s of activeSockets) {
        s.destroy();
      }
      activeSockets.clear();
      await new Promise((resolve) => server.close(() => resolve()));
    },
  };
}

export async function connectViaHttpConnect({
  proxyHost = '127.0.0.1',
  proxyPort,
  targetHost,
  targetPort,
  auth = null,
}) {
  return await new Promise((resolve, reject) => {
    const socket = net.connect(proxyPort, proxyHost, () => {
      const headers = [
        `CONNECT ${targetHost}:${targetPort} HTTP/1.1`,
        `Host: ${targetHost}:${targetPort}`,
      ];
      if (auth) {
        const token = Buffer.from(`${auth.username}:${auth.password ?? ''}`, 'utf8').toString('base64');
        headers.push(`Proxy-Authorization: Basic ${token}`);
      }
      socket.write(`${headers.join('\r\n')}\r\n\r\n`);
    });

    let buf = Buffer.alloc(0);
    const onData = (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      const idx = buf.indexOf('\r\n\r\n');
      if (idx === -1) {
        return;
      }
      socket.removeListener('data', onData);
      const headerText = buf.subarray(0, idx).toString('utf8');
      const statusLine = headerText.split('\r\n')[0] || '';
      if (!statusLine.includes(' 200 ')) {
        socket.destroy();
        reject(new Error(`HTTP CONNECT rejected: ${statusLine}`));
        return;
      }
      const leftover = buf.subarray(idx + 4);
      resolve({ socket, leftover });
    };

    socket.on('data', onData);
    socket.once('error', reject);
  });
}

function ipv6ToBuffer(ip) {
  if (!net.isIPv6(ip)) {
    throw new Error(`Invalid IPv6 address for atyp=0x04: ${ip}`);
  }
  const clean = ip.split('%')[0];
  const halves = clean.split('::');
  if (halves.length > 2) {
    throw new Error(`Invalid IPv6 address: ${ip}`);
  }
  const left = halves[0] ? halves[0].split(':').filter(Boolean) : [];
  const right = halves.length === 2 && halves[1] ? halves[1].split(':').filter(Boolean) : [];
  const missing = 8 - (left.length + right.length);
  if (missing < 0) {
    throw new Error(`Invalid IPv6 group count: ${ip}`);
  }
  const groups = [
    ...left,
    ...Array.from({ length: halves.length === 2 ? missing : 0 }, () => '0'),
    ...right,
  ];
  if (groups.length !== 8) {
    throw new Error(`Expected 8 IPv6 groups: ${ip}`);
  }
  const buf = Buffer.alloc(16);
  for (let i = 0; i < 8; i += 1) {
    buf.writeUInt16BE(Number.parseInt(groups[i], 16), i * 2);
  }
  return buf;
}

export async function connectViaSocks5({
  proxyHost = '127.0.0.1',
  proxyPort,
  targetHost,
  targetPort,
  auth = null,
  atyp = 0x03,
}) {
  return await new Promise((resolve, reject) => {
    const socket = net.connect(proxyPort, proxyHost, () => {
      const methods = auth ? [0x05, 0x02, 0x00, 0x02] : [0x05, 0x01, 0x00];
      socket.write(Buffer.from(methods));
    });

    let stage = 'greeting';
    let buf = Buffer.alloc(0);

    const sendConnect = () => {
      const portBuf = Buffer.alloc(2);
      portBuf.writeUInt16BE(targetPort, 0);
      let req;
      if (atyp === 0x01) {
        const octets = targetHost.split('.').map((n) => Number.parseInt(n, 10));
        if (octets.length !== 4 || octets.some((o) => !Number.isInteger(o) || o < 0 || o > 255)) {
          socket.destroy();
          reject(new Error(`Invalid IPv4 host for atyp=0x01: ${targetHost}`));
          return;
        }
        req = Buffer.concat([
          Buffer.from([0x05, 0x01, 0x00, 0x01]),
          Buffer.from(octets),
          portBuf,
        ]);
      } else if (atyp === 0x04) {
        let ipBuf;
        try {
          ipBuf = ipv6ToBuffer(targetHost);
        } catch (err) {
          socket.destroy();
          reject(err);
          return;
        }
        req = Buffer.concat([
          Buffer.from([0x05, 0x01, 0x00, 0x04]),
          ipBuf,
          portBuf,
        ]);
      } else {
        const hostBuf = Buffer.from(targetHost, 'utf8');
        req = Buffer.concat([
          Buffer.from([0x05, 0x01, 0x00, 0x03, hostBuf.length]),
          hostBuf,
          portBuf,
        ]);
      }
      socket.write(req);
      stage = 'connect';
    };

    const onData = (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      if (stage === 'greeting') {
        if (buf.length < 2) {
          return;
        }
        const ver = buf[0];
        const method = buf[1];
        buf = buf.subarray(2);
        if (ver !== 0x05 || method === 0xff) {
          socket.destroy();
          reject(new Error(`SOCKS5 greeting rejected: method=${method}`));
          return;
        }
        if (method === 0x02) {
          if (!auth) {
            socket.destroy();
            reject(new Error('SOCKS5 server requested auth but no credentials provided'));
            return;
          }
          const u = Buffer.from(auth.username, 'utf8');
          const p = Buffer.from(auth.password ?? '', 'utf8');
          socket.write(Buffer.concat([Buffer.from([0x01, u.length]), u, Buffer.from([p.length]), p]));
          stage = 'auth';
          return;
        }
        sendConnect();
        return;
      }

      if (stage === 'auth') {
        if (buf.length < 2) {
          return;
        }
        const status = buf[1];
        buf = buf.subarray(2);
        if (status !== 0x00) {
          socket.destroy();
          reject(new Error(`SOCKS5 authentication failed: status=${status}`));
          return;
        }
        sendConnect();
        return;
      }

      if (stage === 'connect') {
        if (buf.length < 4) {
          return;
        }
        const rep = buf[1];
        const atyp = buf[3];
        let needed = 0;
        if (atyp === 0x01) needed = 10;
        else if (atyp === 0x04) needed = 22;
        else if (atyp === 0x03) {
          if (buf.length < 5) return;
          needed = 5 + buf[4] + 2;
        } else {
          socket.destroy();
          reject(new Error(`SOCKS5 unexpected atyp=${atyp}`));
          return;
        }
        if (buf.length < needed) {
          return;
        }
        const leftover = buf.subarray(needed);
        socket.removeListener('data', onData);
        if (rep !== 0x00) {
          socket.destroy();
          reject(new Error(`SOCKS5 CONNECT failed: rep=${rep}`));
          return;
        }
        resolve({ socket, leftover });
      }
    };

    socket.on('data', onData);
    socket.once('error', reject);
  });
}

export function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) {
    return false;
  }
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return err?.code === 'EPERM';
  }
}

export async function waitForExit(childOrPid, timeoutMs = 3000) {
  if (typeof childOrPid === 'number') {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (!isPidAlive(childOrPid)) {
        return { exited: true, code: null, signal: null };
      }
      await new Promise((r) => setTimeout(r, 25));
    }
    return { exited: !isPidAlive(childOrPid), code: null, signal: null };
  }

  const child = childOrPid;
  if (child.exitCode !== null || child.signalCode !== null) {
    return { exited: true, code: child.exitCode, signal: child.signalCode };
  }

  return await new Promise((resolve) => {
    const timer = setTimeout(() => {
      cleanup();
      resolve({ exited: false, code: child.exitCode, signal: child.signalCode });
    }, timeoutMs);

    const onExit = (code, signal) => {
      cleanup();
      resolve({ exited: true, code, signal });
    };

    const cleanup = () => {
      clearTimeout(timer);
      child.removeListener('exit', onExit);
    };

    child.once('exit', onExit);
  });
}

export async function forceKillPid(pid) {
  if (!isPidAlive(pid)) {
    return;
  }
  try {
    process.kill(pid, 'SIGKILL');
  } catch {
    // Fallback below
  }
  if (process.platform === 'win32' && isPidAlive(pid)) {
    try {
      execFileSync('taskkill', ['/PID', String(pid), '/T', '/F'], {
        stdio: 'ignore',
        windowsHide: true,
      });
    } catch {
      // Ignore if process already terminated
    }
  }
  await waitForExit(pid, 2000);
}

export async function spawnDummyProcess({ args = [], hangMode = false } = {}) {
  const script = `
    const hang = process.env.E2E_DUMMY_HANG === '1';
    const onStop = () => {
      if (!hang) {
        process.exit(0);
      }
    };
    process.on('SIGTERM', onStop);
    process.on('SIGINT', onStop);
    process.stdin.resume();
    process.stdin.on('data', (chunk) => {
      if (chunk.toString('utf8').includes('EXIT') && !hang) {
        process.exit(0);
      }
    });
    process.stdout.write('READY:' + process.pid + '\\n');
    setInterval(() => {}, 1000);
  `;

  const child = spawn(process.execPath, ['-e', script, '--', ...args], {
    stdio: ['pipe', 'pipe', 'pipe'],
    windowsHide: true,
    env: {
      ...process.env,
      E2E_DUMMY_HANG: hangMode ? '1' : '0',
    },
  });

  await new Promise((resolve, reject) => {
    let stdout = '';
    const timer = setTimeout(() => {
      reject(new Error(`Dummy process timed out before READY: ${stdout}`));
    }, 5000);

    const onData = (chunk) => {
      stdout += chunk.toString('utf8');
      if (stdout.includes(`READY:${child.pid}`)) {
        clearTimeout(timer);
        child.stdout.removeListener('data', onData);
        resolve();
      }
    };
    child.stdout.on('data', onData);
    child.once('error', (err) => {
      clearTimeout(timer);
      reject(err);
    });
    child.once('exit', (code) => {
      if (!stdout.includes(`READY:${child.pid}`)) {
        clearTimeout(timer);
        reject(new Error(`Dummy process exited prematurely with code ${code}`));
      }
    });
  });

  return {
    pid: child.pid,
    child,
    async requestGracefulExit(timeoutMs = 2000) {
      try {
        child.stdin.write('EXIT\n');
      } catch {
        // Ignore closed pipe
      }
      if (!hangMode) {
        child.kill('SIGTERM');
      }
      return await waitForExit(child, timeoutMs);
    },
    async forceKill() {
      await forceKillPid(child.pid);
    },
  };
}

const commandCache = new Map();

export function runWorkspaceCommand(cmd, args, { cwd, cacheKey = null, timeoutMs = 300_000 } = {}) {
  const key = cacheKey || `${cwd || ''}::${cmd}::${args.join(' ')}`;
  if (commandCache.has(key)) {
    return commandCache.get(key);
  }
  if (!cwd || !fs.existsSync(cwd)) {
    throw new Error(`Target working directory does not exist: ${cwd}`);
  }

  let res;
  if (process.platform === 'win32' && (cmd === 'pnpm' || cmd === 'npm')) {
    res = spawnSync('cmd.exe', ['/d', '/c', cmd, ...args], {
      cwd,
      encoding: 'utf8',
      timeout: timeoutMs,
      windowsHide: true,
      maxBuffer: 16 * 1024 * 1024,
    });
  } else {
    res = spawnSync(cmd, args, {
      cwd,
      encoding: 'utf8',
      timeout: timeoutMs,
      windowsHide: true,
      maxBuffer: 16 * 1024 * 1024,
    });
  }

  const out = {
    status: res.status ?? (res.error || res.signal ? 1 : 0),
    stdout: res.stdout || '',
    stderr: res.stderr || '',
    error: res.error ? res.error.message : null,
  };
  commandCache.set(key, out);
  return out;
}

export function runCargoTestFilter(
  crateDir,
  filter = null,
  { testTarget = null, timeoutMs = 300_000 } = {},
) {
  const cargoToml = path.join(crateDir, 'Cargo.toml');
  if (!fs.existsSync(cargoToml)) {
    throw new Error(`Missing Cargo.toml at ${cargoToml}`);
  }
  const args = ['test'];
  if (testTarget) {
    args.push('--test', testTarget);
  }
  if (filter) {
    args.push(filter);
  }
  const res = runWorkspaceCommand('cargo', args, { cwd: crateDir, timeoutMs });
  const combined = `${res.stdout}\n${res.stderr}`;
  if (res.status !== 0) {
    throw new Error(
      `cargo ${args.join(' ')} failed (exit ${res.status}):\n${combined.slice(-2000)}`,
    );
  }

  let totalPassed = 0;
  let totalFailed = 0;
  const re = /test result:\s*ok\.\s*(\d+)\s+passed;\s*(\d+)\s+failed/g;
  let match;
  while ((match = re.exec(combined)) !== null) {
    totalPassed += Number.parseInt(match[1], 10);
    totalFailed += Number.parseInt(match[2], 10);
  }

  if (totalFailed > 0 || totalPassed === 0) {
    throw new Error(
      `cargo ${args.join(' ')} executed ${totalPassed} passed, ${totalFailed} failed (must execute > 0 passing tests)`,
    );
  }

  return { ...res, totalPassed, totalFailed, combined };
}

export function runRustHarnessTest(testsDir, filter, { timeoutMs = 600_000 } = {}) {
  const harnessDir = path.join(testsDir, 'rust_harness');
  const res = runCargoTestFilter(harnessDir, filter, {
    testTarget: 'e2e_probes',
    timeoutMs,
  });
  if (filter && res.totalPassed !== 1) {
    throw new Error(
      `Expected exactly 1 passing rust_harness test for filter "${filter}", got ${res.totalPassed}`,
    );
  }
  return res;
}

export function runBundleProbe(outDir, extraArgs = [], { timeoutMs = 600_000 } = {}) {
  const manifestPath = path.join(RUST_HARNESS_DIR, 'Cargo.toml');
  const buildRes = runWorkspaceCommand(
    'cargo',
    ['build', '--manifest-path', manifestPath, '--bin', 'bundle_probe'],
    {
      cwd: RUST_HARNESS_DIR,
      cacheKey: `cargo-build-bundle_probe::${RUST_HARNESS_DIR}`,
      timeoutMs,
    },
  );
  if (buildRes.status !== 0) {
    const combined = `${buildRes.stdout}\n${buildRes.stderr}`;
    throw new Error(
      `cargo build --bin bundle_probe failed (exit ${buildRes.status}):\n${combined.slice(-2000)}`,
    );
  }

  const binName = process.platform === 'win32' ? 'bundle_probe.exe' : 'bundle_probe';
  const binPath = path.join(RUST_HARNESS_DIR, 'target', 'debug', binName);
  if (!fs.existsSync(binPath)) {
    throw new Error(`Built bundle_probe binary not found at ${binPath}`);
  }

  const runRes = spawnSync(binPath, ['--out', outDir, ...extraArgs], {
    cwd: RUST_HARNESS_DIR,
    encoding: 'utf8',
    timeout: 60_000,
    windowsHide: true,
    maxBuffer: 16 * 1024 * 1024,
  });
  if (runRes.status !== 0 || runRes.error) {
    const errMsg = runRes.error ? runRes.error.message : '';
    throw new Error(
      `bundle_probe failed (exit ${runRes.status}): ${errMsg}\n${runRes.stderr || runRes.stdout}`,
    );
  }

  try {
    return JSON.parse((runRes.stdout || '').trim());
  } catch (err) {
    throw new Error(`Invalid JSON from bundle_probe: ${err.message}\n${runRes.stdout}`);
  }
}
