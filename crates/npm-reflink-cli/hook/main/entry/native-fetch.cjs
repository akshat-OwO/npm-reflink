const NODE_OPTIONS_WITHOUT_EFFECT_ON_FETCHES =
  /^--(?:max[-_](?:old|semi)[-_]space[-_]size=\d+|no-warnings|no-deprecation|trace-warnings)$/;

function nodeOptionWords(text) {
  const words = text.match(/(?:"(?:\\.|[^"\\])*"|[^\s"])+/g) || [];
  return words.map((word) =>
    word.replace(/"((?:\\.|[^"\\])*)"/g, (_, inner) => inner.replace(/\\(.)/g, '$1')),
  );
}

function canonicalPaths(files) {
  const fs = require('node:fs');
  const set = new Set();
  for (const file of files) {
    if (!file) {
      continue;
    }
    set.add(file);
    try {
      set.add(fs.realpathSync(file));
    } catch {
    }
  }
  return set;
}

function isOwnFile(file, allowed) {
  if (!file) {
    return false;
  }
  if (allowed.has(file)) {
    return true;
  }
  try {
    return allowed.has(require('node:fs').realpathSync(file));
  } catch {
    return false;
  }
}

function changesFetches(words, ownFiles) {
  const allowed = canonicalPaths(ownFiles);
  for (let i = 0; i < words.length; i++) {
    const [, flag, joined] = /^(--require|-r)(?:=(.*))?$/.exec(words[i]) || [];
    if (flag) {
      const file = joined === undefined ? words[++i] : joined;
      if (!isOwnFile(file, allowed)) {
        return true;
      }
    } else if (!NODE_OPTIONS_WITHOUT_EFFECT_ON_FETCHES.test(words[i])) {
      return true;
    }
  }
  return false;
}

function readsOpensslCertificates(env, build) {
  return Boolean(build && build.node_shared_openssl && (env.SSL_CERT_DIR || env.SSL_CERT_FILE));
}

function canFetchNatively() {
  if (process.env.NPM_REFLINK_NATIVE_FETCH === '0' || process.platform === 'win32') {
    return false;
  }
  if (readsOpensslCertificates(process.env, process.config.variables)) {
    debugLog('native fetch: off (this Node may read SSL_CERT_DIR or SSL_CERT_FILE)');
    return false;
  }
  const loader = module.parent && module.parent.filename;
  const words = [...process.execArgv, ...nodeOptionWords(process.env.NODE_OPTIONS || '')];
  if (changesFetches(words, [__filename, loader])) {
    debugLog('native fetch: off (Node options may change how npm downloads)');
    return false;
  }
  return true;
}

function endWithInterruptedRun(startedAt, run) {
  const signal = 'SIGINT';
  const end = () => {
    process.removeListener(signal, end);
    if (process.listenerCount(signal) === 0) {
      process.kill(process.pid, signal);
    }
  };
  process.on(signal, end);
  const answer = run();
  if (answer.result && answer.result.status === 'interrupted') {
    writeInterrupted(startedAt, 'node_modules unchanged', {
      color: answer.result.color !== false,
      silent: Boolean(answer.result.silent),
    });
    end();
  } else if (answer.signal === signal) {
    end();
  }
  setImmediate(() => process.removeListener(signal, end));
  return answer;
}
