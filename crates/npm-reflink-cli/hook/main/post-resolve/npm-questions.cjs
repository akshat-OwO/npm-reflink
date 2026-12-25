const FULL_COMMIT = /^[a-f0-9]{40,64}$/;

function questionKind(spec) {
  if (!spec) {
    return null;
  }
  if (spec.registry) {
    return 'package';
  }
  if (spec.type === 'remote') {
    return 'url';
  }
  if (spec.type !== 'git') {
    return null;
  }
  return FULL_COMMIT.test(spec.gitCommittish) ? 'commit' : 'ref';
}

function replyTo(kind, manifest) {
  return kind === 'package' || kind === 'url'
    ? sha256(JSON.stringify(manifest))
    : manifest._resolved;
}

function recordNpmQuestions(pacote) {
  const asked = { questions: [], opts: null, warned: false, unrepeatable: false };
  const { manifest } = pacote;
  process.on('log', (level) => {
    asked.warned ||= level === 'warn' || level === 'error';
  });
  pacote.manifest = function npmReflinkManifest(spec, opts) {
    const reply = manifest.apply(this, arguments);
    const kind = questionKind(spec);
    if (!kind || !opts || opts.avoid || !opts.fullMetadata) {
      asked.unrepeatable = true;
      return reply;
    }
    asked.opts = opts;
    const question = {
      kind,
      name: spec.name,
      spec: spec.raw,
      where: spec.where,
      isRoot: Boolean(opts._isRoot),
      anyAge: !opts.before,
      reply: null,
    };
    asked.questions.push(question);
    return reply.then((manifestOfPackage) => {
      question.reply = replyTo(kind, manifestOfPackage);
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
    return 'npm asked for more than a package, URL or Git commit';
  }
  if (questions.length === 0 || questions.some(({ reply }) => typeof reply !== 'string')) {
    return 'npm got no reply';
  }
  return null;
}

function shareRepliesWithNpm(pacote) {
  const proto = pacote.RegistryFetcher.prototype;
  const { packument } = proto;
  const { manifest } = pacote;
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
  pacote.manifest = function npmReflinkSharedManifest(spec, opts) {
    const url = questionKind(spec) === 'url' ? `${opts.where}:${spec.raw}` : null;
    const reply = replies.get(url) || manifest.apply(this, arguments);
    if (sharing && url) {
      replies.set(url, reply);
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

function askNpm({ pacote, npa }, flat, { kind, spec, where, isRoot, anyAge }) {
  const opts = {
    ...flat,
    where,
    fullMetadata: true,
    before: anyAge ? null : flat.before,
    _isRoot: isRoot,
  };
  return kind === 'ref'
    ? pacote.resolve(spec, opts)
    : pacote.manifest(npa(spec, where), opts).then((manifest) => replyTo(kind, manifest));
}

async function npmStillAnswersTheSame(npm, flat, questions) {
  const endSharing = shareRepliesWithNpm(npm.pacote);
  const asked = questions.filter(({ kind }) => kind !== 'commit');
  let quiet = false;
  let replies;
  try {
    replies = await Promise.all(asked.map((question) => askNpm(npm, flat, question)));
  } finally {
    quiet = endSharing();
  }
  return quiet && replies.every((reply, i) => reply === asked[i].reply);
}

async function hasPreparedCopy(ctx, npmVersion, worker, { name, reply }) {
  const node = { name, resolved: reply, location: reply };
  const { keys, fetchers } = gitSessionKeys(ctx, npmVersion, [node], Date.now());
  if (!keys) {
    return false;
  }
  const { key, hosted } = keys.nodes[reply];
  const found = await worker.request({ op: 'git-lookup', key });
  const sources = found && found.ok && Array.isArray(found.sources) ? found.sources : [];
  if (sources.length === 0 || !hosted || !ctx.probesHosted) {
    return sources.length > 0;
  }
  const { fetcher, tarballUrl } = fetchers.get(reply);
  return sources.includes(await probeHostedTarball(ctx.probesHosted, fetcher, tarballUrl));
}

async function hasPreparedCopies(ctx, npmVersion, worker, commits) {
  const copies = await Promise.all(
    commits.map((commit) => hasPreparedCopy(ctx, npmVersion, worker, commit)),
  );
  return copies.every(Boolean);
}
