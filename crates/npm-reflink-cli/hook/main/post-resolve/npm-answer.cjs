const NPM_ANSWER_FORMAT = 1;
const SHOWN_NOT_RESOLVED = new Set(['color', 'progress', 'unicode']);
const CREDENTIALS = /^(?:\/\/|_|(?:ca|cafile|cert|certfile|email|key|keyfile|otp|username)$)/;
const PROJECT_FILES = ['package-lock.json', 'package.json', 'npm-shrinkwrap.json', 'yarn.lock'];

function sha256(text) {
  return require('node:crypto').createHash('sha256').update(text).digest('hex');
}

function npmAnswerFile(path, root) {
  const store = storeRootOf(path);
  return store && path.join(store, 'v2', 'npm-answers', sha256(root));
}

function readNpmAnswer(fs, path, root) {
  try {
    const answer = JSON.parse(fs.readFileSync(npmAnswerFile(path, root), 'utf8'));
    return answer.format === NPM_ANSWER_FORMAT ? answer : null;
  } catch {
    return null;
  }
}

function writeNpmAnswer(fs, path, root, answer) {
  const file = npmAnswerFile(path, root);
  const staged = `${file}.${process.pid}`;
  fs.mkdirSync(path.dirname(file), { recursive: true });
  try {
    fs.writeFileSync(staged, JSON.stringify({ format: NPM_ANSWER_FORMAT, ...answer }));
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

function recordNpmQuestions(pacote) {
  const asked = { questions: [], warned: false, unrepeatable: false };
  const { manifest } = pacote;
  process.on('log', (level) => {
    asked.warned ||= level === 'warn' || level === 'error';
  });
  pacote.manifest = function npmReflinkManifest(spec, opts) {
    const reply = manifest.apply(this, arguments);
    if (!spec || !spec.registry || !opts || opts.avoid || !opts.fullMetadata) {
      asked.unrepeatable = true;
      return reply;
    }
    const question = {
      spec: spec.raw,
      where: spec.where,
      isRoot: Boolean(opts._isRoot),
      anyAge: !opts.before,
      reply: null,
    };
    asked.questions.push(question);
    return reply.then((manifestOfPackage) => {
      question.reply = sha256(JSON.stringify(manifestOfPackage));
      return manifestOfPackage;
    });
  };
  return asked;
}

function whyNotRepeatable({ questions, warned, unrepeatable }) {
  if (warned) {
    return 'npm printed a warning';
  }
  if (unrepeatable) {
    return 'npm asked for more than registry packages';
  }
  if (questions.length === 0 || questions.some(({ reply }) => reply === null)) {
    return 'npm got no reply';
  }
  return null;
}

function expectNpmAnswer(x, root) {
  const { fs, path, npmDir, npmVersion, npmConfig, npmQuestions, postResolve } = x;
  const hiddenLockfile = 'node_modules/.package-lock.json';
  const digests = () => ({
    ...projectDigests(fs, path, root),
    ...digestFiles(fs, path, root, [hiddenLockfile]),
  });
  let before = null;
  try {
    before = digests();
  } catch (err) {
    debugLog(`npm answer: not saved (${err && err.message})`);
    return () => {};
  }
  return () => {
    try {
      const why = whyNotRepeatable(npmQuestions);
      const { folders } = postResolve.ifUnchanged;
      const changed = () =>
        !sameDigests(before, digests()) ||
        !Object.entries(folders).every(([folder, stamp]) =>
          isFileAsStamped(fs, path.join(root, folder), stamp),
        );
      if (why || changed()) {
        debugLog(`npm answer: not saved, ${why || 'npm changed the project'}`);
        return;
      }
      writeNpmAnswer(fs, path, root, {
        inputs: npmAnswerInputs({ config: npmConfig.config, npmDir, npmVersion }),
        files: before,
        questions: npmQuestions.questions,
      });
      debugLog(`npm answer: saved, ${npmQuestions.questions.length} questions`);
    } catch (err) {
      debugLog(`npm answer: not saved (${err && err.message})`);
    }
  };
}

function shareRepliesWithNpm(pacote) {
  const proto = pacote.RegistryFetcher.prototype;
  const { packument } = proto;
  const replies = new Map();
  let warned = false;
  const listen = (level) => {
    warned ||= level === 'warn' || level === 'error';
  };
  process.on('log', listen);
  let sharing = true;
  proto.packument = function npmReflinkSharedPackument() {
    const key = `${this.fullMetadata}:${this.packumentUrl}`;
    const known = replies.get(key);
    if (known) {
      return known;
    }
    const reply = packument.apply(this, arguments);
    if (sharing) {
      replies.set(key, reply);
    }
    return reply;
  };
  return () => {
    sharing = false;
    process.off('log', listen);
    if (warned) {
      replies.clear();
    }
    return !warned;
  };
}

async function npmStillAnswersTheSame(pacote, flat, questions) {
  const endSharing = shareRepliesWithNpm(pacote);
  let quiet = false;
  let replies;
  try {
    replies = await Promise.all(
      questions.map(({ spec, where, isRoot, anyAge }) =>
        pacote.manifest(spec, {
          ...flat,
          where,
          fullMetadata: true,
          before: anyAge ? null : flat.before,
          _isRoot: isRoot,
        }),
      ),
    );
  } finally {
    quiet = endSharing();
  }
  return quiet && replies.every((reply, i) => sha256(JSON.stringify(reply)) === questions[i].reply);
}
