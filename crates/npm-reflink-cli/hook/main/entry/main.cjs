(function npmReflinkHook() {
  try {
    if (process.env.NPM_REFLINK === '0') {
      return;
    }

    const rawEntry = process.argv[1];
    if (!rawEntry) {
      return;
    }

    const fs = require('node:fs');
    let realEntry;
    try {
      realEntry = fs.realpathSync(rawEntry);
    } catch {
      return;
    }

    const isWin = process.platform === 'win32';
    const normEntry = isWin ? realEntry.replace(/\\/g, '/').toLowerCase() : realEntry;
    if (!normEntry.endsWith('/npm/bin/npm-cli.js') && !normEntry.endsWith('/npm/lib/cli.js')) {
      return;
    }

    const parsed = parseNpmCommand(process.argv.slice(2));
    if (!parsed) {
      return;
    }

    const startedAt = Date.now();
    if (isDebugEnabled()) {
      debugLog(`timeline process=${Math.round(performance.timeOrigin)} hook=${startedAt}`);
      process.once('exit', () => debugLog(`timeline exit=${Date.now()}`));
    }
    const path = require('node:path');

    const npmDir = path.dirname(path.dirname(realEntry));
    let npmMajor = null;
    let npmVersion = null;
    try {
      const npmPkg = JSON.parse(fs.readFileSync(path.join(npmDir, 'package.json'), 'utf8'));
      if (!npmPkg || npmPkg.name !== 'npm' || typeof npmPkg.version !== 'string') {
        return;
      }
      npmVersion = npmPkg.version;
      const major = Number.parseInt(npmPkg.version.split('.')[0], 10);
      if (Number.isInteger(major) && major > 0) {
        npmMajor = major;
      }
    } catch {
      return;
    }
    if (npmMajor === null) {
      return;
    }

    const cwd = process.cwd();
    let canonicalCwd;
    try {
      canonicalCwd = fs.realpathSync(cwd);
    } catch {
      return;
    }

    const rawActive = process.env.NPM_REFLINK_ACTIVE_DIRS || '';
    const activeDirs = rawActive ? rawActive.split(path.delimiter).filter(Boolean) : [];
    const normCwd = isWin ? canonicalCwd.toLowerCase() : canonicalCwd;
    const alreadyActive = activeDirs.some((entry) => {
      let resolved = entry;
      try {
        resolved = fs.realpathSync(entry);
      } catch {
      }
      return (isWin ? resolved.toLowerCase() : resolved) === normCwd;
    });
    if (alreadyActive) {
      debugLog(`skip: cwd already in NPM_REFLINK_ACTIVE_DIRS (${canonicalCwd})`);
      return;
    }

    const nextActiveDirs = activeDirs.concat(canonicalCwd).join(path.delimiter);
    process.env.NPM_REFLINK_ACTIVE_DIRS = nextActiveDirs;
    module.npmReflinkServed = true;

    const bin = resolveBinary(fs, path);
    const ui = progressWanted(npmDir, process.argv.slice(2))
      ? createInstallProgress(startedAt)
      : null;
    const installWithNpm = (note, probedSources, postResolve = null) => {
      const stats = installExtractHook(
        fs,
        path,
        npmDir,
        bin,
        npmVersion,
        probedSources,
        startedAt,
        postResolve,
      );
      installNpmPathUi({ fs, path, npmDir, npmVersion, note, stats, startedAt });
      followNpmProgress(fs, path, npmDir, note);
    };
    if (parsed.extractOnly) {
      installWithNpm(null);
      return;
    }
    if (process.env.NPM_REFLINK_FAST_PATH === '0') {
      debugLog('fallback: NPM_REFLINK_FAST_PATH=0');
      installWithNpm('fast path off (NPM_REFLINK_FAST_PATH=0)');
      return;
    }

    const lifecycleEvents =
      npmMajor >= 12 ? POST_REIFY_ROOT_LIFECYCLE_EVENTS : ROOT_LIFECYCLE_EVENTS;
    const lifecycleApiAvailable = hasNpmLifecycleApi(fs, path, npmDir);
    if (!lifecycleApiAvailable) {
      debugLog('npm lifecycle API unavailable; enabled scripts require fallback');
    }

    const debug = isDebugEnabled();
    const fpArgs = [
      'fast-path',
      '--cwd',
      cwd,
      '--command',
      parsed.command,
      '--os',
      process.platform,
      '--cpu',
      process.arch,
      '--node',
      process.execPath,
      '--node-version',
      process.version,
      '--npm-dir',
      npmDir,
      '--npm-major',
      String(npmMajor),
    ];
    if (!lifecycleApiAvailable) {
      fpArgs.push('--fallback-on-root-scripts');
    }
    if (parsed.rest.length > 0) {
      fpArgs.push('--', ...parsed.rest);
    }
    const prefetchArgs = process.env.NPM_REFLINK_PREFETCH === '0' ? [] : ['--prefetch'];

    const timeoutRaw = Number.parseInt(process.env.NPM_REFLINK_TIMEOUT_MS || '', 10);
    const timeout = Number.isFinite(timeoutRaw) && timeoutRaw > 0 ? timeoutRaw : 120_000;

    const { spawn, spawnSync } = require('node:child_process');
    const parseAnswer = (text) => {
      let parsedResult;
      try {
        parsedResult = JSON.parse(text.trim());
      } catch (err) {
        return { error: `invalid JSON (${err && err.message})` };
      }
      if (!parsedResult || typeof parsedResult !== 'object') {
        return { error: 'non-object JSON response' };
      }
      return { result: parsedResult };
    };

    const runFastPath = (extraArgs, input) => {
      const args = fpArgs.slice();
      const sep = args.indexOf('--');
      const display = ui ? ui.handOff() : [];
      args.splice(sep === -1 ? args.length : sep, 0, ...extraArgs, ...display);
      const spawnedAt = Date.now();
      const res = spawnSync(bin, args, {
        encoding: 'utf8',
        input: input === undefined ? undefined : input,
        stdio: [
          input === undefined ? 'ignore' : 'pipe',
          'pipe',
          debug ? 'inherit' : 'pipe',
          ...(display.length > 0 ? [2] : []),
        ],
        timeout,
        maxBuffer: 64 * 1024 * 1024,
        windowsHide: true,
      });
      const answer = readAnswer(res);
      if (debug) {
        const status = answer.result && typeof answer.result.status === 'string' ? answer.result.status : 'error';
        debugLog(`timeline fast-path start=${spawnedAt} end=${Date.now()} status=${status}`);
      }
      return answer;
    };

    const readAnswer = (res) => {
      if (res.error && res.error.code === 'ENOBUFS') {
        return { error: 'fast-path answer too large (ENOBUFS)' };
      }
      if (res.error) {
        return { spawnError: `spawn error (${res.error.code || res.error.message})` };
      }
      if (res.signal) {
        return { error: `terminated by signal ${res.signal}` };
      }
      if (res.status !== 0) {
        return { error: `fast-path exited with status ${res.status}` };
      }
      const answer = parseAnswer(res.stdout || '');
      showAnswerProgress(answer.result);
      return answer;
    };

    const showAnswerProgress = (answer) => {
      if (!ui || !answer || typeof answer !== 'object') {
        return;
      }
      ui.adopt(answer.progressReport);
      ui.configure({
        show: answer.progress !== false && !answer.silent,
        color: answer.color !== false,
      });
    };

    const probedSources = new Map();
    const fallBackToNpm = (reason, postResolve = null) => {
      debugLog(`fallback: ${reason}`);
      if (debug) {
        debugLog(`timeline fallback=${Date.now()}`);
      }
      installWithNpm(fallbackNote(reason), probedSources, postResolve);
    };

    const postResolveRun = (answer) => {
      if (!answer.postResolve || process.env.NPM_REFLINK_POST_RESOLVE === '0') {
        if (answer.postResolve) {
          debugLog('post-resolve fast-path: off (NPM_REFLINK_POST_RESOLVE=0)');
        }
        return null;
      }
      const args = fpArgs.filter((arg) => arg !== '--fallback-on-root-scripts');
      const sep = args.indexOf('--');
      args.splice(sep === -1 ? args.length : sep, 0, '--resolved-lockfile-stdin');
      return { args, timeout, cwd };
    };

    const reportReasons = (res) => {
      const count = typeof res.reasonCount === 'number' ? res.reasonCount : 0;
      if (count > 1 && Array.isArray(res.reasons)) {
        const planCmd = [
          'npm-reflink',
          'plan',
          '--all-reasons',
          '--json',
          '--node',
          process.execPath,
          '--npm-dir',
          npmDir,
          '--',
          parsed.command,
        ]
          .concat(parsed.rest)
          .map(shellQuote)
          .join(' ');
        debugLog(`fallback: ${count} reasons in all (\`${planCmd}\` lists every lockfile path):`);
        for (const line of res.reasons) {
          debugLog(`fallback:   - ${line}`);
        }
      }
    };

    const startGitSession = () => startSession(['--git-session', ...prefetchArgs]);

    const startSession = (flags, detached = false, stagingTag = null) => {
      const args = fpArgs.slice();
      const sep = args.indexOf('--');
      args.splice(sep === -1 ? args.length : sep, 0, ...flags);
      const answers = [];
      const waiting = [];
      const exitWaiting = [];
      let answered = 0;
      let buffered = '';
      let failure = null;
      let exit = null;
      let timer = null;
      const announced = new Set();
      let granted = false;
      let publishing = false;
      let withdrawn = false;
      const settle = () => {
        while (waiting.length > 0 && (answers.length > 0 || failure)) {
          waiting.shift()(answers.length > 0 ? answers.shift() : { error: failure });
        }
        if (waiting.length === 0 && timer) {
          clearTimeout(timer);
          timer = null;
        }
      };
      const fail = (reason) => {
        if (!failure) {
          failure = reason;
        }
        settle();
      };
      let child = null;
      const terminate = () => {
        if (publishing || !child || exit) {
          return;
        }
        withdrawn = true;
        child.kill('SIGTERM');
      };
      const onNotice = (notice) => {
        if (!stagingTag || !child) {
          return;
        }
        if (notice.notice === 'staging') {
          const abs = ownedStagingPath(path, cwd, notice.path, child.pid, stagingTag);
          if (abs) {
            announced.add(abs);
          } else {
            debugLog(`prefetch session: ignored a staging notice for ${JSON.stringify(notice.path)}`);
          }
        } else if (notice.notice === 'publishing' && !withdrawn && !exit) {
          granted = true;
          publishing = true;
          try {
            child.stdin.write('{"publish":true}\n');
          } catch (err) {
            fail(`write failed (${err && err.message})`);
          }
        }
      };
      try {
        child = spawn(bin, args, {
          stdio: ['pipe', 'pipe', debug ? 'inherit' : 'ignore'],
          windowsHide: true,
          detached,
        });
      } catch (err) {
        fail(`spawn error (${err && (err.code || err.message)})`);
      }
      if (child) {
        child.on('error', (err) => fail(`spawn error (${err && (err.code || err.message)})`));
        child.on('close', (code, signal) => {
          exit = { code, signal };
          fail(
            signal
              ? `terminated by signal ${signal}`
              : code === 0
                ? 'fast-path exited without an answer'
                : `fast-path exited with status ${code}`,
          );
          for (const resolve of exitWaiting.splice(0)) {
            resolve();
          }
        });
        child.stdin.on('error', () => {});
        child.stdout.setEncoding('utf8');
        child.stdout.on('data', (chunk) => {
          buffered += chunk;
          let newline = buffered.indexOf('\n');
          while (newline !== -1) {
            const answer = parseAnswer(buffered.slice(0, newline));
            buffered = buffered.slice(newline + 1);
            newline = buffered.indexOf('\n');
            const result = answer.result;
            if (result && typeof result.notice === 'string' && !Object.hasOwn(result, 'status')) {
              onNotice(result);
              continue;
            }
            answered += 1;
            publishing = false;
            showAnswerProgress(result);
            answers.push(answer);
          }
          if (buffered.length > 64 * 1024 * 1024) {
            fail('fast-path answer too large (ENOBUFS)');
            child.kill();
          }
          settle();
        });
      }
      const exited = (force = true) => {
        if (exit || !child) {
          return Promise.resolve();
        }
        const killer = force ? setTimeout(terminate, timeout) : null;
        return new Promise((resolve) => exitWaiting.push(resolve)).finally(() => {
          if (killer) {
            clearTimeout(killer);
          }
        });
      };
      return {
        get answered() {
          return answered;
        },
        get ended() {
          return Boolean(exit) || failure !== null;
        },
        get failure() {
          return failure;
        },
        get publishing() {
          return publishing;
        },
        next() {
          return new Promise((resolve) => {
            waiting.push(resolve);
            if (!timer && child && !exit) {
              timer = setTimeout(() => {
                timer = null;
                terminate();
              }, timeout);
            }
            settle();
          });
        },
        send(keys) {
          try {
            child.stdin.write(`${JSON.stringify(keys)}\n`);
          } catch (err) {
            fail(`write failed (${err && err.message})`);
          }
        },
        async finish() {
          await exited();
          if (!exit) {
            return { error: failure || 'fast-path did not start' };
          }
          if (exit.signal) {
            return { error: `terminated by signal ${exit.signal}` };
          }
          return exit.code === 0 ? {} : { error: `fast-path exited with status ${exit.code}` };
        },
        close() {
          if (timer) {
            clearTimeout(timer);
            timer = null;
          }
          if (child && !exit) {
            try {
              child.stdin.end();
              terminate();
            } catch {
            }
          }
        },
        release() {
          if (timer) {
            clearTimeout(timer);
            timer = null;
          }
          if (child && !exit) {
            withdrawn = true;
            try {
              child.stdin.end();
            } catch {
            }
          }
        },
        async stop(kill) {
          if (kill) {
            this.close();
          } else {
            this.release();
          }
          await exited(kill);
          this.reclaim();
        },
        whenExited() {
          return exited(false);
        },
        interrupt(signal) {
          if (child && !exit && !publishing) {
            withdrawn = true;
            try {
              child.kill(signal);
            } catch {
            }
          }
        },
        reclaim() {
          if (!child || !exit || granted || announced.size === 0) {
            return 0;
          }
          return reclaimStaging(fs, path, announced, bin, 'prefetch session');
        },
      };
    };

    const forwardInterrupts = (session) => {
      const onSignal = new Map();
      const stopForwarding = () => {
        for (const [signal, listener] of onSignal) {
          process.removeListener(signal, listener);
        }
      };
      for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
        const listener = () => {
          stopForwarding();
          session.interrupt(signal);
          session.whenExited().then(() => {
            session.reclaim();
            if (process.listenerCount(signal) === 0) {
              try {
                process.kill(process.pid, signal);
              } catch {
                process.exit(INTERRUPT_SIGNALS[signal]);
              }
            }
          });
        };
        onSignal.set(signal, listener);
        process.on(signal, listener);
      }
      return stopForwarding;
    };

    const listenForInterrupt = (answer) => {
      const onSignal = new Map();
      const stopListening = () => {
        for (const [signal, listener] of onSignal) {
          process.removeListener(signal, listener);
        }
      };
      for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
        const listener = () => {
          stopListening();
          writeInterrupted(startedAt, 'node_modules unchanged', {
            color: answer.color !== false,
            silent: Boolean(answer.silent),
          });
          if (process.listenerCount(signal) === 0) {
            try {
              process.kill(process.pid, signal);
            } catch {
              process.exit(INTERRUPT_SIGNALS[signal]);
            }
          }
        };
        onSignal.set(signal, listener);
        process.on(signal, listener);
      }
      return stopListening;
    };

    const prefetchWorker = (ctx) =>
      createWorkerClient({
        spawn,
        fs,
        path,
        bin,
        cacheDir: typeof ctx.opts.cache === 'string' ? ctx.opts.cache : null,
      });

    const fetchIntoStore = async (ctx, worker, req, onDownloaded) => {
      if (req.cacheOnly) {
        try {
          await fetchIntoCache(ctx.pacote, `${req.name}@${req.resolved}`, {
            ...ctx.opts,
            resolved: req.resolved,
            integrity: req.integrity || null,
            ...(req.allowRemoteAll ? { allowRemote: 'all' } : {}),
            retry: { ...ctx.opts.retry, retries: 0 },
          });
        } catch (err) {
          if (err && err.code) {
            throw err;
          }
          throw new Error(`${req.location}: ${err && err.message}`);
        } finally {
          onDownloaded();
        }
        noteTimeline('lastStored');
        return false;
      }
      try {
        const how = await downloadIntoStore({
          spawn,
          bin,
          pacote: ctx.pacote,
          worker,
          spec: `${req.name}@${req.resolved}`,
          opts: {
            ...ctx.opts,
            resolved: req.resolved,
            ...(req.allowRemoteAll ? { allowRemote: 'all' } : {}),
            ...(req.isRoot ? { _isRoot: true } : {}),
            retry: { ...ctx.opts.retry, retries: 0 },
          },
          integrity: req.integrity,
          onDownloaded,
        });
        noteTimeline('lastStored');
        return how === 'streamed';
      } catch (err) {
        fastPathFailed.add(req.integrity);
        if (err && err.code) {
          throw err;
        }
        throw new Error(`${req.location}: ${err && err.message}`);
      }
    };

    const probeGitSources = async (ctx, probes, fetchers, keys, allowMissing) => {
      const probeStart = Date.now();
      const answers = await Promise.all(
        probes.map(async (probe) => {
          const known = fetchers.get(probe.location);
          const source = known
            ? await probeHostedTarball(
                { fs, path, pacote: ctx.pacote, fallsBack: ctx.fallsBack },
                known.fetcher,
                known.tarballUrl,
              )
            : null;
          if (known && source) {
            probedSources.set(known.fetcher.resolved, source);
          }
          return { probe, source };
        }),
      );
      debugLog(`git probes: ${probes.length} in ${Date.now() - probeStart}ms`);
      for (const { probe, source } of answers) {
        if (!source) {
          return { fallback: `git probe failed for ${probe.location}` };
        }
        const recorded = Array.isArray(probe.sources) && probe.sources.includes(source);
        if (!recorded && !allowMissing) {
          return { fallback: `git-miss: no record of the ${source} for ${probe.location}` };
        }
        keys.nodes[probe.location].source = source;
      }
      return {};
    };

    const prefetchInGitSession = async (ctx, answer, nodes, fetchers, keys, aside) => {
      const requests = Array.isArray(answer.prefetch) ? answer.prefetch : [];
      const prepares = Array.isArray(answer.gitPrepare) ? answer.gitPrepare : [];
      const probes = Array.isArray(answer.gitProbe) ? answer.gitProbe : [];
      if (requests.length + prepares.length + probes.length === 0) {
        return { fallback: 'status=prefetch with nothing to fetch' };
      }
      const byLocation = new Map(nodes.map((node) => [node.location, node]));
      let preparation = null;
      if (prepares.length > 0) {
        try {
          preparation = ctx.gitPreparation();
        } catch (err) {
          return { fallback: `git-prepare: ${err && err.message}` };
        }
        for (const req of prepares) {
          if (!byLocation.has(req.location) || !keys.nodes[req.location]) {
            return { fallback: `git-prepare: ${req.location} is not a Git dependency of the plan` };
          }
        }
        if (ctx.command === 'ci') {
          const prefix = ctx.captured && ctx.captured.config && ctx.captured.config.localPrefix;
          const projectDir = typeof prefix === 'string' && prefix ? prefix : process.cwd();
          try {
            const moved = aside.move(await ciTreeDirs(path, ctx.npmDir, projectDir));
            if (moved > 0) {
              debugLog(`git prepare: moved ${moved} node_modules aside, as npm ci empties them`);
            }
          } catch (err) {
            return {
              fallback: `git-prepare: could not empty node_modules as npm ci does (${err && (err.code || err.message)})`,
            };
          }
        }
      }
      const prefetchStart = Date.now();
      const worker = prefetchWorker(ctx);
      if (ctx.opts.progress === false && ui) {
        ui.close();
      }
      const progress = prefetchProgress(requests.length, prepares.length);
      let streamed = 0;
      const prepareOne = async (req) => {
        const node = byLocation.get(req.location);
        const entry = keys.nodes[req.location];
        let prepared;
        try {
          prepared = await prepareGitDependency(
            preparation,
            `${node.name}@${node.resolved}`,
            {
              ...ctx.opts,
              resolved: node.resolved,
              integrity: null,
              _isRoot: Boolean(node.rootDependency),
            },
            Boolean(entry.hosted),
          );
        } catch (err) {
          const failures = failedGitPreparations.get(node.resolved) || [];
          failures.push(err);
          failedGitPreparations.set(node.resolved, failures);
          const message = String((err && (err.code || err.message)) || err).split('\n')[0];
          throw new Error(`git prepare failed for ${req.location} (${message})`);
        }
        if (!prepared.integrity) {
          throw new Error(`git prepare failed for ${req.location} (no SHA-512)`);
        }
        const ingested = await worker.request({
          op: 'git-ingest',
          key: { ...entry.key, source: prepared.source },
          integrity: prepared.integrity,
        });
        if (!ingested || !ingested.ok || !ingested.recorded) {
          const why = ingested ? ingested.error || ingested.ingested : 'worker unavailable';
          throw new Error(`git ingest failed for ${req.location} (${why})`);
        }
        debugLog(`git prepared ${prepared.source} ${req.location}`);
        if (entry.hosted) {
          entry.source = prepared.source;
          const known = fetchers.get(req.location);
          if (known) {
            probedSources.set(known.fetcher.resolved, prepared.source);
          }
        }
        progress.tickGit();
      };
      const stopListening = listenForInterrupt(answer);
      const run = async () => {
        const [fetched, others] = await Promise.all([
          settleBounded(
            requests,
            prefetchLimit(ctx.opts),
            (req) => requestOrigin(req.resolved),
            async (req, release) => {
              const wasStreamed = await fetchIntoStore(ctx, worker, req, release);
              streamed += wasStreamed ? 1 : 0;
              progress.tick(req.name);
            },
          ),
          Promise.allSettled([
            ...(probes.length > 0
              ? [
                  probeGitSources(ctx, probes, fetchers, keys, true).then((res) => {
                    if (res.fallback) {
                      throw new Error(res.fallback);
                    }
                  }),
                ]
              : []),
            ...prepares.map(prepareOne),
          ]),
        ]);
        return [...fetched, ...others];
      };
      const outcomes = prepares.length > 0 ? await withProcessEnv(ctx.env, run) : await run();
      stopListening();
      progress.done();
      debugLog(
        `prefetch: ${requests.length} packages (${streamed} streamed), ${prepares.length} Git prepared, ${probes.length} probed in ${Date.now() - prefetchStart}ms`,
      );
      logPrefetchTimeline(prefetchStart, requests.length);
      const failed = outcomes.find((outcome) => outcome.status === 'rejected');
      if (failed) {
        const err = failed.reason;
        const message = (err && (err.code || err.message)) || String(err);
        return {
          fallback: /^git (?:prepare|ingest|probe) failed|^git-miss/.test(message)
            ? message
            : `prefetch failed (${message})`,
        };
      }
      return { downloaded: requests.length, prepared: prepares.length };
    };

    const treesAside = () => {
      const trees = [];
      const listeners = new Map();
      const stop = () => {
        for (const [event, listener] of listeners) {
          process.removeListener(event, listener);
        }
        listeners.clear();
      };
      const putBack = () => {
        stop();
        const moved = trees.splice(0);
        if (moved.length > 0) {
          putTreesBack(fs, moved);
          debugLog(`git prepare: put ${moved.length} node_modules back`);
        }
      };
      const arm = () => {
        for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
          const listener = () => {
            putBack();
            if (process.listenerCount(signal) === 0) {
              try {
                process.kill(process.pid, signal);
              } catch {
                process.exit(INTERRUPT_SIGNALS[signal]);
              }
            }
          };
          listeners.set(signal, listener);
          process.on(signal, listener);
        }
        const onExit = () => putBack();
        listeners.set('exit', onExit);
        process.on('exit', onExit);
      };
      return {
        move(dirs) {
          const moved = moveTreesAside(fs, path, dirs);
          if (moved.length > 0 && trees.length === 0) {
            arm();
          }
          trees.push(...moved);
          return moved.length;
        },
        putBack,
        discard() {
          stop();
          discardTrees(fs, path, trees.splice(0), bin);
        },
      };
    };

    const gitFastPath = async (first) => {
      const aside = treesAside();
      let outcome;
      try {
        outcome = await gitSessionFastPath(first, aside);
        return outcome;
      } finally {
        try {
          if (outcome && outcome.result && outcome.result.status === 'done') {
            aside.discard();
          } else {
            aside.putBack();
          }
        } catch (err) {
          debugLog(`git prepare: could not settle node_modules moved aside (${err && err.message})`);
        }
      }
    };

    const gitSessionFastPath = async (first, aside) => {
      if (!Array.isArray(first.gitNodes) || first.gitNodes.length === 0) {
        return { fallback: 'status=git without Git dependencies' };
      }
      const keysStart = Date.now();
      if (ui) {
        ui.start('Checking store');
      }
      const session = startGitSession();
      try {
        const [loaded, opening] = await Promise.all([
          loadNpmContext({ fs, path, npmDir, npmVersion, command: parsed.command }).then(
            (ctx) => ({ ctx }),
            (err) => ({ err }),
          ),
          session.next(),
        ]);
        if (loaded.err) {
          return { fallback: `git-key: npm config unavailable (${loaded.err && loaded.err.message})` };
        }
        const { ctx } = loaded;
        if (!opening.result) {
          return { fallback: opening.error };
        }
        if (opening.result.status !== 'git') {
          return await finishGitSession(session, opening, [], ctx);
        }
        const nodes = Array.isArray(opening.result.gitNodes) ? opening.result.gitNodes : [];
        if (nodes.length === 0) {
          return { fallback: 'status=git without Git dependencies' };
        }
        const keys = { nodes: {} };
        const fetchers = new Map();
        const warnings = [];
        for (const node of nodes) {
          let fetcher;
          try {
            fetcher = ctx.getFetcher(`${node.name}@${node.resolved}`, {
              ...ctx.opts,
              resolved: node.resolved,
              integrity: null,
              _isRoot: Boolean(node.rootDependency),
            });
          } catch (err) {
            return { fallback: `git-key: ${node.location}: ${err && (err.code || err.message)}` };
          }
          const facts = gitFetchFacts(ctx.pacote, fetcher, ctx.env, ctx.canTellSource);
          const config = facts.cacheable ? gitChildConfig(ctx.captured, fetcher, ctx.env) : null;
          if (!config) {
            return { fallback: `git-key: ${node.location} has no Git Memo key` };
          }
          keys.nodes[node.location] = {
            key: {
              ...keyToolchain(npmVersion, ctx.env),
              resolved: node.resolved,
              ignoreScripts: Boolean(ctx.opts.ignoreScripts),
              config,
            },
            hosted: facts.hosted,
          };
          fetchers.set(node.location, { fetcher, tarballUrl: facts.tarballUrl });
          if (node.hasIntegrity) {
            warnings.push(`skipping integrity check for git dependency ${fetcher.spec.fetchSpec}`);
          }
        }
        debugLog(`git keys: ${nodes.length} in ${Date.now() - keysStart}ms`);
        session.send(keys);
        if (ui) {
          ui.start('Installing from store');
        }
        let res = await session.next();
        const counts = { downloaded: 0, prepared: 0 };
        while (res.result && (res.result.status === 'git_probe' || res.result.status === 'prefetch')) {
          if (res.result.status === 'git_probe') {
            const probes = Array.isArray(res.result.gitProbe) ? res.result.gitProbe : [];
            const probed = await probeGitSources(
              ctx,
              probes,
              fetchers,
              keys,
              prefetchArgs.length > 0,
            );
            if (probed.fallback) {
              return probed;
            }
          } else {
            const fetched = await prefetchInGitSession(ctx, res.result, nodes, fetchers, keys, aside);
            if (fetched.fallback) {
              return fetched;
            }
            counts.downloaded += fetched.downloaded;
            counts.prepared += fetched.prepared;
          }
          session.send(keys);
          if (ui) {
            ui.start('Installing from store');
          }
          res = await session.next();
        }
        return await finishGitSession(session, res, warnings, ctx, counts);
      } finally {
        session.close();
      }
    };

    const finishGitSession = async (session, res, warnings, ctx, counts = {}) => {
      if (!res.result) {
        return { fallback: res.error };
      }
      const exited = await session.finish();
      if (exited.error) {
        return { fallback: exited.error };
      }
      debugLog(`git session: ${session.answered} answers from one fast-path run`);
      const { status } = res.result;
      if (status === 'done' || status === 'noop') {
        return {
          result: res.result,
          warnings,
          npmConfig: ctx,
          downloaded: counts.downloaded || 0,
          prepared: counts.prepared || 0,
        };
      }
      reportReasons(res.result);
      return { fallback: `status=${status} reason=${res.result.reason || 'unknown'}` };
    };

    const prefetchFastPath = async (first) => {
      if (!Array.isArray(first.prefetch) || first.prefetch.length === 0) {
        return { fallback: 'status=prefetch without packages' };
      }
      const prefetchStart = Date.now();
      const stagingTag = first.earlyStaging
        ? require('node:crypto').randomBytes(8).toString('hex')
        : null;
      const session = stagingTag
        ? startSession(
            ['--prefetch-session', '--staging-tag', stagingTag, ...prefetchArgs],
            true,
            stagingTag,
          )
        : null;
      let following = Boolean(session);
      let running = false;
      try {
        let ctx;
        try {
          ctx = await loadNpmContext({ fs, path, npmDir, npmVersion, command: parsed.command });
        } catch (err) {
          return { fallback: `prefetch: npm config unavailable (${err && err.message})` };
        }
        const worker = prefetchWorker(ctx);
        const asked = new Set();
        let answer = first;
        let downloaded = 0;
        let rounds = 0;
        for (;;) {
          const requests = Array.isArray(answer.prefetch) ? answer.prefetch : [];
          if (requests.length === 0) {
            return { fallback: 'status=prefetch without packages' };
          }
          for (const req of requests) {
            const key = `${req.location}\0${req.resolved}`;
            if (asked.has(key)) {
              return { fallback: `prefetch: ${req.location} is still missing after fetching it` };
            }
            asked.add(key);
          }
          const roundStart = Date.now();
          let streamed = 0;
          if (ctx.opts.progress === false && ui) {
            ui.close();
          }
          const progress = prefetchProgress(requests.length);
          const stopListening = listenForInterrupt(answer);
          const outcomes = await settleBounded(
            requests,
            prefetchLimit(ctx.opts),
            (req) => requestOrigin(req.resolved),
            async (req, release) => {
              const wasStreamed = await fetchIntoStore(ctx, worker, req, release);
              streamed += wasStreamed ? 1 : 0;
              if (following && !req.cacheOnly) {
                session.send({ stored: req.integrity });
              }
              progress.tick(req.name);
            },
          );
          stopListening();
          progress.done();
          debugLog(
            `prefetch: ${requests.length} packages in ${Date.now() - roundStart}ms (${streamed} streamed)`,
          );
          logPrefetchTimeline(roundStart, requests.length);
          const failed = outcomes.find((outcome) => outcome.status === 'rejected');
          if (failed) {
            const err = failed.reason;
            return { fallback: `prefetch failed (${err && (err.code || err.message)})` };
          }
          downloaded += requests.length;
          rounds += 1;
          const cacheOnly = requests.some((req) => req.cacheOnly);
          if (following && session.ended) {
            following = false;
            debugLog(`prefetch: session ended early (${session.failure}), running the Fast-Path again`);
            session.reclaim();
          }
          let res;
          if (following) {
            if (ui) {
              ui.start('Installing from store');
            }
            const runStart = Date.now();
            running = true;
            session.send(cacheOnly ? { fetched: true, cacheOnly: true } : { fetched: true });
            const stopForwarding = forwardInterrupts(session);
            res = await session.next();
            stopForwarding();
            running = false;
            if (debug) {
              const runStatus = res.result && typeof res.result.status === 'string' ? res.result.status : 'error';
              debugLog(`timeline fast-path start=${runStart} end=${Date.now()} status=${runStatus}`);
            }
          } else {
            res = runFastPath(cacheOnly ? prefetchArgs : []);
          }
          if (!res.result) {
            return { fallback: res.error || res.spawnError };
          }
          const { status } = res.result;
          if (status === 'done' || status === 'noop') {
            if (following) {
              const exited = await session.finish();
              if (exited.error) {
                return { fallback: exited.error };
              }
            }
            if (rounds > 1) {
              debugLog(`prefetch: ${downloaded} packages in ${Date.now() - prefetchStart}ms in all`);
            }
            return { result: res.result, warnings: [], downloaded };
          }
          if (cacheOnly && status === 'prefetch') {
            answer = res.result;
            continue;
          }
          reportReasons(res.result);
          return { fallback: `status=${status} reason=${res.result.reason || 'unknown'}` };
        }
      } finally {
        if (session) {
          await session.stop(running);
        }
      }
    };

    const Module = require('node:module');
    const origLoad = Module._load;

    const deferToMain = (task) => {
      let deferred = false;
      Module._load = function npmReflinkDeferredMain(request, parent, isMain) {
        if (!isMain || deferred) {
          return origLoad.apply(this, arguments);
        }
        deferred = true;
        Module._load = origLoad;
        const self = this;
        const args = arguments;
        const runNpm = () => origLoad.apply(self, args);
        task()
          .catch((err) => ({ fallback: `fast-path failed (${err && err.message})` }))
          .then((outcome) => {
            if (outcome.result) {
              startFinish(
                outcome.result,
                runNpm,
                outcome.warnings,
                outcome.npmConfig,
                outcome.downloaded || 0,
                outcome.prepared || 0,
              );
              return;
            }
            fallBackToNpm(outcome.fallback);
            runNpm();
          });
        return {};
      };
    };

    let retired = 0;
    try {
      retired = retireTreesAside(fs, path, bin);
    } catch (err) {
      debugLog(`could not retire node_modules left aside (${err && err.message})`);
    }
    if (retired > 0) {
      debugLog(`retired ${retired} node_modules an interrupted install left aside`);
    }
    const first = runFastPath(prefetchArgs);
    if (first.spawnError) {
      debugLog(`fallback: ${first.spawnError}`);
      if (ui) {
        ui.close();
      }
      return;
    }
    if (first.error) {
      fallBackToNpm(first.error);
      return;
    }
    const result = first.result;
    if (result.status === 'git') {
      deferToMain(() => gitFastPath(result));
      return;
    }
    if (result.status === 'prefetch') {
      deferToMain(() => prefetchFastPath(result));
      return;
    }
    if (result.status !== 'done' && result.status !== 'noop') {
      fallBackToNpm(
        `status=${result.status} reason=${result.reason || 'unknown'}`,
        postResolveRun(result),
      );
      reportReasons(result);
      return;
    }

    function startFinish(
      result,
      runNpm,
      gitWarnings = [],
      npmConfig = null,
      downloaded = 0,
      prepared = 0,
    ) {
    const scriptPlan = Array.isArray(result.scriptPlan) ? result.scriptPlan : [];
    const binPhases = Array.isArray(result.binPhases) ? result.binPhases : [];
    const unreviewedScripts = Array.isArray(result.unreviewedScripts)
      ? result.unreviewedScripts
      : [];
    const ignoreScripts = Boolean(result.ignoreScripts);
    const silent = Boolean(result.silent);
    const added = typeof result.added === 'number' && result.added >= 0 ? result.added : 0;
    const removed = typeof result.removed === 'number' && result.removed >= 0 ? result.removed : 0;
    const changed = typeof result.changed === 'number' && result.changed >= 0 ? result.changed : 0;
    const publishedTrees =
      result.status === 'done' && Array.isArray(result.publishedTrees) ? result.publishedTrees : [];
    let rollbackWhere = cwd;

    const lockfileSave =
      result.lockfileSave &&
      typeof result.lockfileSave.file === 'string' &&
      typeof result.lockfileSave.contents === 'string'
        ? result.lockfileSave
        : null;
    const hiddenLockfileSave =
      typeof result.hiddenLockfileSave === 'string' ? result.hiddenLockfileSave : null;
    const saveLockfile = (where) => {
      if (lockfileSave) {
        fs.writeFileSync(path.join(where, lockfileSave.file), lockfileSave.contents);
        debugLog(`saved ${lockfileSave.file}`);
      }
      if (hiddenLockfileSave) {
        fs.writeFileSync(
          path.join(where, 'node_modules', '.package-lock.json'),
          hiddenLockfileSave,
        );
        debugLog('synced node_modules/.package-lock.json on no-op install');
      }
    };

    const deprecations = showsWarnings(result.loglevel || 'notice')
      ? resultDeprecations(result, () => npmTextCleaner(npmDir))
      : [];
    const engineWarnings = resultEngineWarnings(result);
    const configWarnings = resultConfigWarnings(result);
    const writeSummary = (where, count, options = {}) => {
      const { silentNow = silent, colorNow = result.color !== false, warnedByNpm = false } =
        options;
      if (ui) {
        ui.close();
      }
      if (!warnedByNpm && showsWarnings(result.loglevel || 'notice')) {
        writeNpmWarnings(npmDir, configWarnings.map((w) => [w.message]), colorNow);
        writeEngineWarnings(npmDir, engineWarnings, colorNow);
      }
      const write = options.write || ((line) => process.stdout.write(`${line}\n`));
      const mode = installUiMode({ silent: silentNow, color: colorNow });
      if (!mode) {
        if (!warnedByNpm) {
          writeDeprecations(deprecations, colorNow);
        }
        if (!silentNow) {
          write(formatSummaryLine(count, startedAt, removed, changed));
        }
        return;
      }
      const { deps, total } = installUiData(fs, path, where);
      const lines = renderInstallUi(mode, {
        added: count,
        removed,
        changed,
        total,
        elapsedMs: Math.max(0, Date.now() - startedAt),
        npmVersion,
        deps,
        sources: (() => {
          const fetched = Math.min(downloaded, count);
          const built = Math.min(prepared, count - fetched);
          return [
            `${count - fetched - built} from store`,
            `${fetched} downloaded`,
            ...(built > 0 ? [`${built} prepared`] : []),
          ];
        })(),
        deprecations: mode.minimal ? [] : deprecations,
      });
      process.stdout.write(`${lines.join('\n')}\n`);
    };
    const disarmInterrupt =
      scriptPlan.length > 0 && publishedTrees.length > 0
        ? armInterruptRollback(
            () =>
              rollbackPublishedTrees(spawnSync, bin, rollbackWhere, publishedTrees, parsed.command),
            (rolledBack) =>
              writeInterrupted(
                startedAt,
                rolledBack
                  ? 'node_modules rolled back'
                  : 'node_modules may be incomplete; run npm install again',
                { color: result.color !== false, silent },
              ),
          )
        : () => {};

    debugLog(
      `dispatch version=${HOOK_VERSION} status=${result.status} added=${added} scripts=${scriptPlan.length} unreviewed=${unreviewedScripts.length} npmMajor=${npmMajor}`,
    );

    const hasAllowScriptsReporter =
      npmMajor >= 12 ||
      (npmMajor === 11 && fs.existsSync(path.join(npmDir, 'lib/utils/check-allow-scripts.js')));
    const reportableUnreviewed = hasAllowScriptsReporter ? unreviewedScripts : [];
    const needsRootLifecycle =
      !ignoreScripts && hasRootLifecycleScripts(fs, path, cwd, lifecycleEvents);
    const needsNpmApi =
      result.timing ||
      scriptPlan.length > 0 ||
      needsRootLifecycle ||
      reportableUnreviewed.length > 0 ||
      gitWarnings.length > 0;
    const buildCandidates = Array.isArray(result.buildCandidates) ? result.buildCandidates : [];
    const candidateLocations = new Set(
      buildCandidates.filter((c) => c && typeof c.location === 'string').map((c) => c.location),
    );
    const serveBeforeNpm =
      scriptPlan.length > 0 &&
      !needsRootLifecycle &&
      reportableUnreviewed.length === 0 &&
      gitWarnings.length === 0 &&
      process.env.NPM_REFLINK_BUILD_CACHE !== '0' &&
      scriptPlan.every((item) => !item.isWorkspace && candidateLocations.has(item.location));

    let npmWritesTiming = false;
    const serveWithoutNpm = async () => {
      let loaded = npmConfig;
      if (loaded) {
        debugLog('build cache: keyed on the npm config the Git keys came from');
      } else {
        try {
          loaded = await loadNpmConfig({ path, npmDir, npmVersion, command: parsed.command });
        } catch (err) {
          debugLog(`build cache: npm config unavailable before npm loads (${err && err.message})`);
          return null;
        }
      }
      const { config } = loaded.captured;
      npmWritesTiming = Boolean(config.get('timing'));
      const buildCache = createBuildCache({
        spawn,
        fs,
        path,
        bin,
        loadConfig: () => buildCacheConfig(config, loaded.env),
        flat: loaded.flat,
        env: loaded.env,
        npmVersion,
        candidates: buildCandidates,
        where: config.localPrefix || cwd,
      });
      if (buildCache) {
        await serveBuildCache(buildCache);
      }
      return buildCache;
    };

    const serveBuildCache = async (buildCache) => {
      if (ui) {
        ui.start('Restoring builds');
      }
      await buildCache.serve();
      if (ui) {
        if (buildCache.hits.size > 0) {
          ui.done(`Restored ${pluralCount(buildCache.hits.size, 'build')} from cache`);
        } else {
          ui.idle();
        }
      }
    };

    const finishServed = (buildCache) => {
      try {
        for (const phase of binPhases) {
          linkBinPhase(fs, path, spawnSync, bin, buildCache.where, phase.links, new Set());
        }
      } catch (binErr) {
        disarmInterrupt();
        rollbackPublishedTrees(spawnSync, bin, buildCache.where, publishedTrees, parsed.command);
        throw binErr;
      }
      disarmInterrupt();
      buildCache.report();
      saveLockfile(buildCache.where);
      const hiddenLockPath = path.join(buildCache.where, 'node_modules', '.package-lock.json');
      try {
        const now = new Date();
        fs.utimesSync(hiddenLockPath, now, now);
      } catch {
      }
      writeSummary(buildCache.where, added);
      process.exitCode = 0;
    };

    const finishFastPath = async (api, served = null) => {
      if (api) {
        const { ExitHandler, Npm, log, output, runScript, getError, outputError } = api;

        const exitHandler = new ExitHandler({ process });
        const npm = new Npm();
        exitHandler.setNpm(npm);
        exitHandler.registerUncaughtHandlers();

        let err;
        let handledByNpmLoad = false;
        try {
          try {
            await npm.load();
          } catch (loadErr) {
            handledByNpmLoad = true;
            throw loadErr;
          }

          process.env.npm_command = parsed.command;
          if (typeof npm.config.logWarnings === 'function') {
            npm.config.logWarnings();
          }
          if (
            typeof npm.config.getUnknownConfigs === 'function' &&
            !npm.config.get('strict-npmrc')
          ) {
            for (const where of ['builtin', 'project', 'user', 'global']) {
              for (const u of npm.config.getUnknownConfigs(where)) {
                const display = u.baseKey ? `"${u.baseKey}" (${u.key})` : `"${u.key}"`;
                log.warn(
                  `Unknown ${u.where} config ${display}. This will stop working in the next ` +
                    'major version of npm. See `npm help npmrc` for supported config options.',
                );
              }
            }
          }
          for (const args of engineWarnings) {
            log.warn('EBADENGINE', ...args);
          }
          for (const message of gitWarnings) {
            log.warn(message);
          }
          const npmColor = typeof npm.color === 'boolean' ? npm.color : result.color !== false;
          const uiShowsWarnings = Boolean(
            installUiMode({ silent: Boolean(npm.silent), color: npmColor }),
          );
          if (!uiShowsWarnings) {
            for (const { id, message } of resultDeprecations(result)) {
              log.warn('deprecated', `${id}: ${message}`);
            }
          }
          const where = npm.prefix || cwd;
          rollbackWhere = where;
          const effectiveScriptShell = npm.config.get('script-shell') || undefined;
          const foregroundScripts = Boolean(npm.config.get('foreground-scripts'));
          const depStdio = foregroundScripts ? 'inherit' : 'pipe';

          const trashedLocations = new Set();
          const trashedUncountedLocations = new Set();
          const trashedBins = new Set();

          let buildCache = served;
          if (buildCache) {
            if (buildCache.where !== where) {
              debugLog(`build cache: served under ${buildCache.where}, npm prefix is ${where}`);
            }
            buildCache.rekey(buildCacheConfig(npm.config), process.env);
          } else {
            buildCache = createBuildCache({
              spawn,
              fs,
              path,
              bin,
              loadConfig: () => buildCacheConfig(npm.config),
              flat: npm.flatOptions || {},
              env: process.env,
              npmVersion,
              candidates: buildCandidates,
              where,
            });
            if (buildCache) {
              await serveBuildCache(buildCache);
            }
          }
          let buildSaved = !buildCache;
          let nextBinPhase = 0;
          const linkBinPhasesBefore = (upTo) => {
            while (nextBinPhase < binPhases.length && binPhases[nextBinPhase].before <= upTo) {
              const phase = binPhases[nextBinPhase];
              nextBinPhase += 1;
              try {
                linkBinPhase(fs, path, spawnSync, bin, where, phase.links, trashedLocations);
              } catch (binErr) {
                disarmInterrupt();
                rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
                throw binErr;
              }
            }
          };
          if (ui && foregroundScripts) {
            ui.close();
          }
          const scriptsToRun = scriptPlan.filter(
            (item) => !(buildCache && !item.isWorkspace && buildCache.hits.has(item.location)),
          ).length;
          let scriptsRan = 0;
          if (ui && scriptsToRun > 0) {
            ui.start('Running scripts', { total: scriptsToRun });
          }
          for (const [index, item] of scriptPlan.entries()) {
            linkBinPhasesBefore(index);
            if (!buildSaved && item.isWorkspace) {
              buildSaved = true;
              await buildCache.save(trashedLocations);
            }
            if (trashedLocations.has(item.location)) {
              continue;
            }
            const built = Boolean(buildCache) && !item.isWorkspace && buildCache.hits.has(item.location);

            const pkgDir = path.resolve(where, item.cwdRel);
            let pkg;
            try {
              pkg = JSON.parse(fs.readFileSync(path.join(pkgDir, 'package.json'), 'utf8'));
            } catch {
              pkg = {};
            }
            if (!pkg._id && pkg.name && pkg.version) {
              pkg._id = `${pkg.name}@${pkg.version}`;
            }

            const env = {
              npm_package_json: path.join(pkgDir, 'package.json'),
              npm_package_optional: boolEnv(item.optional),
              npm_package_dev: boolEnv(item.dev),
              npm_package_peer: boolEnv(item.peer),
              npm_package_dev_optional: boolEnv(item.devOptional && !item.dev && !item.optional),
              npm_package_resolved: item.resolvedUnset ? undefined : (item.resolved ?? null),
              npm_package_integrity: item.integrity ?? null,
            };
            if (typeof item.nodePath === 'string' && item.nodePath !== '') {
              env.NODE_PATH = [path.resolve(where, item.nodePath), process.env.NODE_PATH]
                .filter(Boolean)
                .join(path.delimiter);
            }

            try {
              if (!built) {
                log.info(
                  'run',
                  pkg._id,
                  item.event,
                  item.location,
                  (pkg.scripts && pkg.scripts[item.event]) || '',
                );
                if (ui) {
                  ui.update({ done: scriptsRan, detail: `${pkg.name || item.location} ${item.event}` });
                }
                scriptsRan += 1;
                await runScript({
                  event: item.event,
                  path: pkgDir,
                  pkg,
                  stdio: depStdio,
                  env,
                  scriptShell: effectiveScriptShell,
                });
                if (ui) {
                  ui.update({ done: scriptsRan });
                }
              }
            } catch (scriptErr) {
              if (item.optional) {
                debugLog(
                  `optional script failed (${item.location} ${item.event}): ${scriptErr && scriptErr.message}`,
                );
                const toTrash =
                  Array.isArray(item.optionalRemovePaths) && item.optionalRemovePaths.length > 0
                    ? item.optionalRemovePaths
                    : [item.location];
                for (const loc of toTrash) {
                  log.verbose('reify', 'failed optional dependency', path.resolve(where, loc));
                  trashedLocations.add(loc);
                }
                if (Array.isArray(item.optionalRemoveUncountedPaths)) {
                  for (const loc of item.optionalRemoveUncountedPaths) {
                    trashedUncountedLocations.add(loc);
                  }
                }
                if (Array.isArray(item.optionalRemoveBins)) {
                  for (const binRel of item.optionalRemoveBins) {
                    trashedBins.add(binRel);
                  }
                }
                continue;
              }
              disarmInterrupt();
              rollbackPublishedTrees(spawnSync, bin, where, publishedTrees, parsed.command);
              throw scriptErr;
            }
          }
          linkBinPhasesBefore(Infinity);
          if (ui && scriptsRan > 0) {
            ui.done(`Ran ${pluralCount(scriptsRan, 'script')}`);
          }

          if (!buildSaved) {
            await buildCache.save(trashedLocations);
          }
          disarmInterrupt();
          if (buildCache) {
            buildCache.report();
          }

          let effectiveAdded = added;
          if (trashedLocations.size > 0) {
            pruneTrashedOptionalDeps(
              fs,
              path,
              where,
              trashedLocations,
              trashedBins,
              result.hiddenLockfileFormat,
            );
            let trashedCounted = 0;
            for (const loc of trashedLocations) {
              if (!trashedUncountedLocations.has(loc)) {
                trashedCounted += 1;
              }
            }
            effectiveAdded = Math.max(0, effectiveAdded - trashedCounted);
          } else if (scriptPlan.length > 0) {
            const hiddenLockPath = path.join(where, 'node_modules', '.package-lock.json');
            try {
              const now = new Date();
              fs.utimesSync(hiddenLockPath, now, now);
            } catch {
            }
          }
          saveLockfile(where);

          if (needsRootLifecycle) {
            if (ui) {
              ui.close();
            }
            for (const event of lifecycleEvents) {
              await runScript({
                path: where,
                args: [],
                scriptShell: effectiveScriptShell,
                stdio: 'inherit',
                event,
              });
            }
          }

          writeSummary(where, effectiveAdded, {
            silentNow: Boolean(npm.silent),
            colorNow: npmColor,
            warnedByNpm: true,
            write: (line) => output.standard(line),
          });
          if (!npm.silent) {
            const remainingUnreviewed = reportableUnreviewed.filter(
              (entry) => !trashedLocations.has(entry.location),
            );
            emitUnreviewedScriptsWarning(log, npmMajor, remainingUnreviewed);
          }
        } catch (e) {
          disarmInterrupt();
          err = e;
          debugLog(`lifecycle script failed: ${err && err.message}`);
          if (!handledByNpmLoad && npm.loaded) {
            const errorInfo = getError(err, { npm });
            Object.assign(err, errorInfo);
            outputError(errorInfo);
          }
        }

        if (!handledByNpmLoad && npm.loaded) {
          npm.finish(err);
        }
        exitHandler.exit(err);
        return;
      }

      saveLockfile(cwd);
      writeSummary(cwd, added);

      process.exitCode = 0;
    };

      const onFinishError = (err) => {
        disarmInterrupt();
        debugLog(`lifecycle script failed: ${err && err.message}`);
        const code = err && typeof err.code === 'number' && err.code > 0 ? err.code : 1;
        process.exitCode = code;
      };
      const finishWithNpm = (served) => {
        if (ui && !preloadNpmDisplay(fs, path, npmDir)) {
          ui.close();
        }
        let api;
        try {
          api = loadNpmLifecycleApi(path, npmDir);
        } catch (err) {
          debugLog(`fallback: npm lifecycle API failed to load (${err && err.message})`);
          disarmInterrupt();
          runNpm();
          return;
        }
        finishFastPath(api, served).catch(onFinishError);
      };
      if (serveBeforeNpm) {
        serveWithoutNpm()
          .catch((err) => {
            debugLog(`build cache: serving before npm loads failed (${err && err.message})`);
            return null;
          })
          .then((served) => {
            const misses = served
              ? scriptPlan.filter((item) => !served.hits.has(item.location)).length
              : scriptPlan.length;
            if (served && misses === 0 && !npmWritesTiming) {
              debugLog('npm load skipped: the build cache served every script');
              finishServed(served);
              return;
            }
            debugLog(
              `npm load: ${misses} of ${scriptPlan.length} scripts still run${npmWritesTiming ? ' (timing)' : ''}`,
            );
            finishWithNpm(served);
          })
          .catch(onFinishError);
        return;
      }
      if (needsNpmApi) {
        finishWithNpm(null);
        return;
      }
      finishFastPath(null).catch(onFinishError);
    }

    let intercepted = false;
    Module._load = function npmReflinkInterceptMain(request, parent, isMain) {
      if (isMain && !intercepted) {
        intercepted = true;
        Module._load = origLoad;
        const self = this;
        const args = arguments;
        let main = {};
        startFinish(result, () => {
          main = origLoad.apply(self, args);
        });
        return main;
      }
      return origLoad.apply(this, arguments);
    };
  } catch (err) {
    debugLog(`caught unexpected error: ${err && err.message}`);
    const ui = installProgress();
    if (ui) {
      ui.close();
    }
  }
})();
