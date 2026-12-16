const REGEX_AFTER_KEYWORDS = new Set([
  'await',
  'case',
  'delete',
  'do',
  'else',
  'in',
  'instanceof',
  'new',
  'of',
  'return',
  'throw',
  'typeof',
  'void',
  'yield',
]);

function stripJsComments(source) {
  const n = source.length;
  const special = /[/'"`{}]/g;
  const braces = [];
  let out = '';
  let i = 0;
  while (i < n) {
    special.lastIndex = i;
    const found = special.exec(source);
    if (!found) {
      out += source.slice(i);
      break;
    }
    out += source.slice(i, found.index);
    i = found.index;
    const c = source[i];
    const next = source[i + 1];
    if (c === '/' && next === '/') {
      const nl = source.indexOf('\n', i);
      i = nl === -1 ? n : nl;
    } else if (c === '/' && next === '*') {
      const close = source.indexOf('*/', i + 2);
      if (close === -1) {
        return null;
      }
      const comment = source.slice(i, close + 2);
      out += comment.includes('\n') ? comment.replace(/[^\n]/g, '') : ' ';
      i = close + 2;
    } else if (c === "'" || c === '"') {
      let j = i + 1;
      while (j < n && source[j] !== c) {
        if (source[j] === '\n') {
          return null;
        }
        j += source[j] === '\\' ? 2 : 1;
      }
      if (j >= n) {
        return null;
      }
      out += source.slice(i, j + 1);
      i = j + 1;
    } else if (c === '`' || (c === '}' && braces[braces.length - 1] === '`')) {
      if (c === '}') {
        braces.pop();
      }
      let j = i + 1;
      while (j < n && source[j] !== '`' && !(source[j] === '$' && source[j + 1] === '{')) {
        j += source[j] === '\\' ? 2 : 1;
      }
      if (j >= n) {
        return null;
      }
      if (source[j] === '`') {
        out += source.slice(i, j + 1);
        i = j + 1;
      } else {
        braces.push('`');
        out += source.slice(i, j + 2);
        i = j + 2;
      }
    } else if (c === '/' && regexMayStartAfter(out)) {
      let j = i + 1;
      let inClass = false;
      while (j < n && (inClass || source[j] !== '/')) {
        if (source[j] === '\n') {
          return null;
        }
        if (source[j] === '\\') {
          j += 1;
        } else if (source[j] === '[') {
          inClass = true;
        } else if (source[j] === ']') {
          inClass = false;
        }
        j += 1;
      }
      if (j >= n) {
        return null;
      }
      j += 1;
      while (j < n && /[a-z]/i.test(source[j])) {
        j += 1;
      }
      out += source.slice(i, j);
      i = j;
    } else {
      if (c === '{') {
        braces.push('{');
      } else if (c === '}' && braces.pop() !== '{') {
        return null;
      }
      out += c;
      i += 1;
    }
  }
  if (braces.length !== 0) {
    return null;
  }
  return out.replace(/[ \t]+$/gm, '');
}

function regexMayStartAfter(out) {
  let k = out.length - 1;
  while (k >= 0 && /\s/.test(out[k])) {
    k -= 1;
  }
  if (k < 0) {
    return true;
  }
  if (/[\w$#]/.test(out[k])) {
    let start = k;
    while (start > 0 && /[\w$#]/.test(out[start - 1])) {
      start -= 1;
    }
    return REGEX_AFTER_KEYWORDS.has(out.slice(start, k + 1));
  }
  return '(,=:[!&|?{};+-*%<>~^'.includes(out[k]);
}

function reifyMethodSpan(code, header) {
  const start = code.indexOf(header);
  if (start === -1 || code.indexOf(header, start + 1) !== -1) {
    return null;
  }
  const bodyStart = start + header.length;
  const end = code.indexOf('\n  }\n', bodyStart - 1);
  if (end === -1) {
    return null;
  }
  return { start, end: end + '\n  }'.length, body: code.slice(bodyStart - 1, end) };
}

function dropAll(text, re) {
  let count = 0;
  const rest = text.replace(re, () => {
    count += 1;
    return '';
  });
  return { rest, count };
}

function reifyStatementBlock(body, guard, close = '\n    }\n') {
  const m = guard.exec(body);
  if (!m) {
    return null;
  }
  const from = m.index + m[0].length;
  const end = body.indexOf(close, from - 1);
  if (end === -1) {
    return null;
  }
  return { start: m.index, end: end + close.length, block: body.slice(from, end) };
}
