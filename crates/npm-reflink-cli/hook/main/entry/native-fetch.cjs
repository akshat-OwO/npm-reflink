const NODE_OPTIONS_WITHOUT_EFFECT_ON_FETCHES =
  /^--(?:max[-_](?:old|semi)[-_]space[-_]size=\d+|no-warnings|no-deprecation|trace-warnings)$/;

function nodeOptionWords(text) {
  const words = text.match(/(?:"(?:\\.|[^"\\])*"|[^\s"])+/g) || [];
  return words.map((word) =>
    word.replace(/"((?:\\.|[^"\\])*)"/g, (_, inner) => inner.replace(/\\(.)/g, '$1')),
  );
}

function isOwnFile(file, ownFiles) {
  if (!file) {
    return false;
  }
  if (ownFiles.includes(file)) {
    return true;
  }
  const { realpathSync } = require('node:fs');
  const real = (name) => {
    try {
      return realpathSync(name);
    } catch {
      return null;
    }
  };
  const target = real(file);
  return target !== null && ownFiles.some((own) => own && real(own) === target);
}

function changesFetches(words, ownFiles) {
  for (let i = 0; i < words.length; i++) {
    const [, flag, joined] = /^(--require|-r)(?:=(.*))?$/.exec(words[i]) || [];
    if (flag) {
      const file = joined === undefined ? words[++i] : joined;
      if (!isOwnFile(file, ownFiles)) {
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

function loadsOnly(file, options) {
  return [' ', '='].some(
    (joint) =>
      options === `--require${joint}${file}` || options === `--require${joint}"${file}"`,
  );
}

function canFetchNatively() {
  const { env } = process;
  if (env.NPM_REFLINK_NATIVE_FETCH === '0' || process.platform === 'win32') {
    return false;
  }
  const namesCertificates = env.SSL_CERT_DIR || env.SSL_CERT_FILE;
  if (namesCertificates && readsOpensslCertificates(env, process.config.variables)) {
    debugLog('native fetch: off (this Node may read SSL_CERT_DIR or SSL_CERT_FILE)');
    return false;
  }
  const loader = module.parent && module.parent.filename;
  if (process.execArgv.length === 0 && loadsOnly(loader, env.NODE_OPTIONS)) {
    return true;
  }
  const words = [...process.execArgv, ...nodeOptionWords(env.NODE_OPTIONS || '')];
  if (changesFetches(words, [__filename, loader])) {
    debugLog('native fetch: off (Node options may change how npm downloads)');
    return false;
  }
  return true;
}
