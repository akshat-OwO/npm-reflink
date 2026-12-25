const NPM_ANSWER_FORMAT = 1;
const SHOWN_NOT_RESOLVED = new Set(['color', 'progress', 'unicode']);
const CREDENTIALS = /^(?:\/\/|_|(?:ca|cafile|cert|certfile|email|key|keyfile|otp|username)$)/;
const PROJECT_FILES = ['package-lock.json', 'package.json', 'npm-shrinkwrap.json', 'yarn.lock'];

function sha256(text) {
  return require('node:crypto').createHash('sha256').update(text).digest('hex');
}

function npmAnswersFolder(path) {
  const store = storeRootOf(path);
  return store && path.join(store, 'v2', 'npm-answers');
}

function npmAnswerFile(path, root, isCi) {
  const folder = npmAnswersFolder(path);
  const name = Buffer.from(blake3Base64(Buffer.from(root)), 'base64').toString('hex');
  return folder && path.join(folder, name + (isCi ? '-ci' : ''));
}

function mayUseNpmAnswer({ ifUnchanged, installsIfConfirmed }) {
  return Boolean(installsIfConfirmed || (ifUnchanged && ifUnchanged.confirmable));
}

function readNpmAnswer(fs, path, root, isCi) {
  const folder = npmAnswersFolder(path);
  if (!folder || !fs.existsSync(folder)) {
    return null;
  }
  try {
    const answer = JSON.parse(fs.readFileSync(npmAnswerFile(path, root, isCi), 'utf8'));
    return answer.format === NPM_ANSWER_FORMAT ? answer : null;
  } catch {
    return null;
  }
}

function touchNpmAnswer(fs, path, root, isCi) {
  const now = new Date();
  try {
    fs.utimesSync(npmAnswerFile(path, root, isCi), now, now);
  } catch (err) {
    debugLog(`npm answer: not marked as used (${err && err.message})`);
  }
}

function writeNpmAnswer(fs, path, root, isCi, answer) {
  const file = npmAnswerFile(path, root, isCi);
  const folder = path.dirname(file);
  const staged = path.join(folder, `.tmp-${require('node:crypto').randomUUID()}`);
  fs.mkdirSync(folder, { recursive: true, mode: 0o700 });
  try {
    const saved = JSON.stringify({ format: NPM_ANSWER_FORMAT, ...answer });
    fs.writeFileSync(staged, saved, { mode: 0o600 });
    fs.renameSync(staged, file);
  } catch (err) {
    fs.rmSync(staged, { force: true });
    throw err;
  }
}

function resolvingConfig(config) {
  const settings = {};
  for (const key in config.list[0]) {
    if (!SHOWN_NOT_RESOLVED.has(key) && !CREDENTIALS.test(key)) {
      settings[key] = config.get(key);
    }
  }
  return encodeConfigLayer(settings);
}

function npmAnswerInputs({ config, npmDir, npmVersion }) {
  const inputs = [
    HOOK_VERSION,
    [npmDir, npmVersion],
    [process.execPath, process.versions, process.platform, process.arch],
    process.argv.slice(2),
    resolvingConfig(config),
  ];
  return sha256(JSON.stringify(inputs));
}

function digestFiles(fs, path, root, files) {
  const digests = {};
  for (const file of files) {
    try {
      digests[file] = sha256(fs.readFileSync(path.join(root, file)));
    } catch (err) {
      if (err.code !== 'ENOENT') {
        throw err;
      }
      digests[file] = null;
    }
  }
  return digests;
}

function projectDigests(fs, path, root) {
  const { packages } = JSON.parse(fs.readFileSync(path.join(root, 'package-lock.json'), 'utf8'));
  const manifests = Object.keys(packages)
    .filter((location) => location !== '' && !/(?:^|\/)node_modules\//.test(location))
    .map((location) => `${location}/package.json`);
  return digestFiles(fs, path, root, [...PROJECT_FILES, ...manifests]);
}

function sameDigests(before, after) {
  return Object.keys(before).every((file) => before[file] === after[file]);
}

function isSameJson(text, other) {
  return text === other || JSON.stringify(JSON.parse(text)) === JSON.stringify(JSON.parse(other));
}

function acceptsLockfile({ fs, path, npmLockfile }, root) {
  const locked = fs.readFileSync(path.join(root, 'package-lock.json'), 'utf8');
  return typeof npmLockfile === 'string' && isSameJson(npmLockfile, locked);
}

function keepsFolders({ fs, path, postResolve }, root) {
  return Object.entries(postResolve.ifUnchanged.folders).every(([folder, stamp]) =>
    isFileAsStamped(fs, path.join(root, folder), stamp),
  );
}

function expectNpmAnswer(x, root) {
  const { fs, path, npmDir, npmVersion, npmConfig, npmQuestions, postResolve } = x;
  const isCi = postResolve.installsIfConfirmed;
  const installed = isCi ? [] : ['node_modules/.package-lock.json'];
  const digests = () => ({
    ...projectDigests(fs, path, root),
    ...digestFiles(fs, path, root, installed),
  });
  let before = null;
  try {
    before = digests();
  } catch (err) {
    debugLog(`npm answer: not saved (${err && err.message})`);
    return async () => {};
  }
  const isCopied = async () => {
    const commits = npmQuestions.questions.filter(({ kind }) => kind === 'commit');
    if (commits.length === 0) {
      return true;
    }
    const ctx = {
      captured: npmConfig,
      env: process.env,
      opts: npmQuestions.opts,
      pacote: x.pacote,
      getFetcher: x.getFetcher,
      canTellSource: x.clonesTracked && Boolean(x.tarballFallsBack),
    };
    return hasPreparedCopies(ctx, npmVersion, x.ensureClient(ctx.opts), commits);
  };
  return async () => {
    try {
      const why =
        whyNotRepeatable(npmQuestions) ||
        ((await isCopied()) ? null : 'this machine has no copy of a Git commit');
      const keeps = isCi ? acceptsLockfile : keepsFolders;
      if (why || !sameDigests(before, digests()) || !keeps(x, root)) {
        fs.rmSync(npmAnswerFile(path, root, isCi), { force: true });
        debugLog(`npm answer: not saved, ${why || 'npm changed the project'}`);
        return;
      }
      writeNpmAnswer(fs, path, root, isCi, {
        inputs: npmAnswerInputs({ config: npmConfig.config, npmDir, npmVersion }),
        files: before,
        questions: npmQuestions.questions,
        rulesOutLinked: postResolve.rulesOutLinked,
      });
      debugLog(`npm answer: saved, ${npmQuestions.questions.length} questions`);
    } catch (err) {
      debugLog(`npm answer: not saved (${err && err.message})`);
    }
  };
}
