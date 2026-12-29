const NODE_FIELDS = ['name', 'version', 'whileInstalling', 'location', 'isWorkspace', 'dependents'];
const EDGE_FIELDS = ['type', 'name', 'spec', 'bundled', 'error', 'from'];
const CHALK_CODES = {
  red: [31, 39],
  blue: [34, 39],
  magenta: [35, 39],
  cyan: [36, 39],
  blueBright: [94, 39],
  magentaBright: [95, 39],
  bold: [1, 22],
  dim: [2, 22],
  underline: [4, 24],
};

function inOrder(from, fields) {
  const out = {};
  for (const field of fields) {
    if (from[field] !== undefined) {
      out[field] = from[field];
    }
  }
  return out;
}

function asNpmBuildsIt(explanation) {
  const node = (from) => {
    const out = inOrder(from, NODE_FIELDS);
    if (out.whileInstalling) {
      out.whileInstalling = inOrder(out.whileInstalling, ['name', 'version', 'path']);
    }
    if (out.dependents) {
      out.dependents = out.dependents.map(edge);
    }
    return out;
  };
  const edge = (from) => {
    const out = inOrder(from, EDGE_FIELDS);
    out.from = node(out.from);
    return out;
  };
  const { code, force, isMine, strictPeerDeps, current, peerConflict } = explanation;
  const conflict = () =>
    'location' in peerConflict || 'name' in peerConflict
      ? node(peerConflict)
      : {
          current: peerConflict.current && node(peerConflict.current),
          peer: peerConflict.peer && node(peerConflict.peer),
        };
  return {
    code,
    edge: edge(explanation.edge),
    dep: node(explanation.dep),
    force,
    isMine,
    strictPeerDeps,
    current: current && node(current),
    peerConflict: peerConflict && conflict(),
  };
}

function overriddenPeers(result) {
  return Array.isArray(result.overriddenPeers)
    ? result.overriddenPeers.map((explanation) => [
        'ERESOLVE',
        'overriding peer dependency',
        asNpmBuildsIt(explanation),
      ])
    : [];
}

function chalkLike(paint) {
  const styled = (open, close) => {
    const style = (text) => {
      const painted = String(text).replace(/\r?\n/g, (line) => `${close}${line}${open}`);
      return paint && painted ? `${open}${painted}${close}` : String(text);
    };
    return new Proxy(style, {
      get: (_style, name) => {
        const codes = CHALK_CODES[name];
        return codes
          ? styled(`${open}\x1b[${codes[0]}m`, `\x1b[${codes[1]}m${close}`)
          : styled(open, close);
      },
    });
  };
  return styled('', '');
}

function writeOverriddenPeers(npmDir, warnings, color) {
  if (warnings.length === 0) {
    return;
  }
  const { explain } = require(
    require('node:path').join(npmDir, 'lib', 'utils', 'explain-eresolve.js'),
  );
  const chalk = chalkLike(paintsStderr(color));
  for (const [title, message, explanation] of warnings) {
    writeNpmWarnings(npmDir, [[title, message]], color);
    let explained;
    try {
      explained = explain(explanation, chalk, 2);
    } catch {
      continue;
    }
    writeNpmWarnings(npmDir, [[null, explained]], color);
  }
}
