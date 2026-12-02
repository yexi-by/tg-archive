import fs from 'node:fs';
import path from 'node:path';
import { WORKSPACE_ROOT } from './fixtures.mjs';

export function matchRustRawStringStart(src, i) {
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
  while (pos < src.length && src[pos] === '#') {
    hashes += 1;
    pos += 1;
  }
  if (src[pos] !== '"') {
    return null;
  }
  return { openQuoteEnd: pos + 1, hashes };
}

export function skipRustRawString(src, startIdx, hashes) {
  let i = startIdx;
  while (i < src.length) {
    if (src[i] === '"') {
      let matched = true;
      for (let h = 0; h < hashes; h += 1) {
        if (src[i + 1 + h] !== '#') {
          matched = false;
          break;
        }
      }
      if (matched) {
        return i + 1 + hashes;
      }
    }
    i += 1;
  }
  return src.length;
}

export function skipRustQuotedString(src, quoteIdx) {
  let i = quoteIdx + 1;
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

export function skipRustCharLiteral(src, tickIdx) {
  if (src[tickIdx + 1] === '\\') {
    let i = tickIdx + 2;
    if (src[i] === 'x') {
      i += 3;
    } else if (src[i] === 'u' && src[i + 1] === '{') {
      const close = src.indexOf('}', i + 2);
      i = close === -1 ? i + 2 : close + 1;
    } else {
      i += 1;
    }
    if (src[i] === "'") {
      return i + 1;
    }
    return null;
  }
  if (tickIdx + 2 < src.length && src[tickIdx + 2] === "'") {
    return tickIdx + 3;
  }
  return null;
}

export function stripRustComments(src) {
  let out = '';
  let i = 0;
  while (i < src.length) {
    if (src[i] === '/' && src[i + 1] === '/') {
      while (i < src.length && src[i] !== '\n') {
        i += 1;
      }
      continue;
    }
    if (src[i] === '/' && src[i + 1] === '*') {
      let depth = 1;
      i += 2;
      while (i < src.length && depth > 0) {
        if (src[i] === '/' && src[i + 1] === '*') {
          depth += 1;
          i += 2;
        } else if (src[i] === '*' && src[i + 1] === '/') {
          depth -= 1;
          i += 2;
        } else {
          if (src[i] === '\n') {
            out += '\n';
          }
          i += 1;
        }
      }
      continue;
    }
    const rawStart = matchRustRawStringStart(src, i);
    if (rawStart) {
      const end = skipRustRawString(src, rawStart.openQuoteEnd, rawStart.hashes);
      out += src.slice(i, end);
      i = end;
      continue;
    }
    if ((src[i] === 'b' || src[i] === 'c') && src[i + 1] === '"' && (i === 0 || !/[A-Za-z0-9_]/.test(src[i - 1]))) {
      const end = skipRustQuotedString(src, i + 1);
      out += src.slice(i, end);
      i = end;
      continue;
    }
    if (src[i] === '"') {
      const end = skipRustQuotedString(src, i);
      out += src.slice(i, end);
      i = end;
      continue;
    }
    if (src[i] === 'b' && src[i + 1] === "'" && (i === 0 || !/[A-Za-z0-9_]/.test(src[i - 1]))) {
      const end = skipRustCharLiteral(src, i + 1);
      if (end !== null) {
        out += src.slice(i, end);
        i = end;
        continue;
      }
    }
    if (src[i] === "'") {
      const end = skipRustCharLiteral(src, i);
      if (end !== null) {
        out += src.slice(i, end);
        i = end;
        continue;
      }
    }
    out += src[i];
    i += 1;
  }
  return out;
}

export function stripRustCommentsAndTests(src) {
  const noComments = stripRustComments(src);
  let out = '';
  let i = 0;
  const cfgTestRe = /^#\[\s*cfg\s*\(\s*test\s*\)\s*\]/;

  while (i < noComments.length) {
    const rawStart = matchRustRawStringStart(noComments, i);
    if (rawStart) {
      const end = skipRustRawString(noComments, rawStart.openQuoteEnd, rawStart.hashes);
      out += noComments.slice(i, end);
      i = end;
      continue;
    }
    if ((noComments[i] === 'b' || noComments[i] === 'c') && noComments[i + 1] === '"' && (i === 0 || !/[A-Za-z0-9_]/.test(noComments[i - 1]))) {
      const end = skipRustQuotedString(noComments, i + 1);
      out += noComments.slice(i, end);
      i = end;
      continue;
    }
    if (noComments[i] === '"') {
      const end = skipRustQuotedString(noComments, i);
      out += noComments.slice(i, end);
      i = end;
      continue;
    }
    if (noComments[i] === "'") {
      const end = skipRustCharLiteral(noComments, i);
      if (end !== null) {
        out += noComments.slice(i, end);
        i = end;
        continue;
      }
    }
    if (noComments[i] === '#') {
      const m = cfgTestRe.exec(noComments.slice(i));
      if (m) {
        let j = i + m[0].length;
        let depth = 0;
        let sawBrace = false;
        while (j < noComments.length) {
          const rs = matchRustRawStringStart(noComments, j);
          if (rs) {
            j = skipRustRawString(noComments, rs.openQuoteEnd, rs.hashes);
            continue;
          }
          if (noComments[j] === '"') {
            j = skipRustQuotedString(noComments, j);
            continue;
          }
          if (noComments[j] === "'") {
            const end = skipRustCharLiteral(noComments, j);
            if (end !== null) {
              j = end;
              continue;
            }
          }
          if (noComments[j] === '{') {
            depth += 1;
            sawBrace = true;
          } else if (noComments[j] === '}') {
            depth -= 1;
            if (sawBrace && depth === 0) {
              j += 1;
              break;
            }
          } else if (!sawBrace && noComments[j] === ';') {
            j += 1;
            break;
          }
          j += 1;
        }
        i = j;
        continue;
      }
    }
    out += noComments[i];
    i += 1;
  }
  return out;
}

/**
 * Reads either a single Rust source file (e.g. `src-tauri/src/models.rs`)
 * or a multi-file Rust module directory (e.g. `src-tauri/src/telegram/exporter`),
 * concatenating all non-test `.rs` files deterministically.
 */
export function readRustModuleSource(relPath) {
  const full = path.join(WORKSPACE_ROOT, relPath);
  if (fs.existsSync(full) && fs.statSync(full).isFile()) {
    return fs.readFileSync(full, 'utf8');
  }
  const dirPath = full.endsWith('.rs') ? full.slice(0, -3) : full;
  if (fs.existsSync(dirPath) && fs.statSync(dirPath).isDirectory()) {
    const files = fs
      .readdirSync(dirPath)
      .filter((name) => name.endsWith('.rs') && name !== 'tests.rs')
      .sort();
    return files
      .map((name) => fs.readFileSync(path.join(dirPath, name), 'utf8'))
      .join('\n');
  }
  throw new Error(`Missing Rust module source: ${relPath}`);
}
