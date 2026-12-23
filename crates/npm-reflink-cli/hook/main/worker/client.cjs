function dirIdentity(fs, dir) {
  try {
    const st = fs.lstatSync(dir, { bigint: true });
    return st.isDirectory() ? `${st.dev}:${st.ino}` : null;
  } catch {
    return null;
  }
}

function pathExists(fs, p) {
  try {
    fs.lstatSync(p);
    return true;
  } catch {
    return false;
  }
}

function recoverBuildExtract(fs, path, dest, claim, pid, id) {
  const base = path.basename(dest);
  const parent = path.dirname(dest);
  const staging = path.join(parent, `.npm-reflink-stage.npm-reflink-tmp-${pid}-b${id}-${base}`);
  const remove = (dir) => {
    try {
      fs.rmSync(dir, { recursive: true, force: true });
    } catch {
    }
  };
  try {
    if (!claim || typeof claim.dest !== 'string' || typeof claim.staging !== 'string') {
      remove(staging);
      debugLog(`build restore interrupted before it moved anything; ${dest} untouched`);
      return null;
    }
    const displaced = [];
    try {
      const aside = `.npm-reflink-stage.npm-reflink-old-${pid}-`;
      for (const name of fs.readdirSync(parent)) {
        const p = path.join(parent, name);
        if (name.startsWith(aside) && dirIdentity(fs, p) === claim.dest) {
          displaced.push(p);
        }
      }
    } catch {
    }
    const now = dirIdentity(fs, dest);
    const stagingNow = dirIdentity(fs, staging);
    if (now === claim.dest) {
      if (stagingNow === claim.staging) {
        const nested = path.join(dest, 'node_modules');
        const stagedNested = path.join(staging, 'node_modules');
        if (!pathExists(fs, nested) && dirIdentity(fs, stagedNested)) {
          fs.renameSync(stagedNested, nested);
        }
        remove(staging);
      }
      debugLog(`build restore interrupted before the swap; recovered ${dest}`);
      return null;
    }
    if (now === claim.staging) {
      if (stagingNow === claim.dest) {
        remove(staging);
      }
      displaced.forEach(remove);
      debugLog(`build restore interrupted after the swap; kept ${dest}`);
      return { ok: true, hit: true };
    }
    if (!pathExists(fs, dest) && stagingNow === claim.staging && displaced.length > 0) {
      fs.renameSync(staging, dest);
      displaced.forEach(remove);
      debugLog(`build restore interrupted mid-swap; completed ${dest}`);
      return { ok: true, hit: true };
    }
    if (stagingNow === claim.staging || stagingNow === claim.dest) {
      remove(staging);
    }
    displaced.forEach(remove);
    debugLog(`build restore interrupted; another install replaced ${dest}` +
      `, so npm runs its scripts`);
  } catch (err) {
    debugLog(`build restore recovery failed for ${dest}: ${err && err.message}`);
  }
  return null;
}

function createWorkerClient({ spawn, fs, path, bin, cacheDir }) {
  const timeoutRaw = Number.parseInt(process.env.NPM_REFLINK_WORKER_TIMEOUT_MS || '', 10);
  const timeoutMs = Number.isFinite(timeoutRaw) && timeoutRaw > 0 ? timeoutRaw : 60_000;
  const pending = new Map();
  let child = null;
  let exited = false;
  let closed = false;
  let nextId = 1;
  let buffered = '';
  let hasDeferredWork = false;
  let foregroundPending = 0;
  let holds = 0;

  const client = { dead: false, request };

  function setRef(active) {
    for (const handle of [child, child && child.stdout, child && child.stdin]) {
      try {
        if (handle) {
          if (active) {
            handle.ref();
          } else {
            handle.unref();
          }
        }
      } catch {
      }
    }
  }

  function settlePending() {
    const entries = [...pending.entries()];
    pending.clear();
    foregroundPending = 0;
    for (const [id, entry] of entries) {
      clearTimeout(entry.timer);
      let res = null;
      if ((entry.msg.op === 'extract' || entry.msg.op === 'git-extract') && child && child.pid) {
        const staging = path.join(
          path.dirname(entry.msg.dest),
          `.npm-reflink-x-${child.pid}-${id}-${path.basename(entry.msg.dest)}`,
        );
        try {
          fs.rmSync(staging, { recursive: true, force: true });
        } catch {
        }
      } else if (entry.msg.op === 'build-extract' && child && child.pid) {
        res = recoverBuildExtract(fs, path, entry.msg.dest, entry.local.claim, child.pid, id);
      }
      entry.resolve(res);
    }
  }

  client.abandon = () => {
    client.dead = true;
    if (child && child.pid && !exited) {
      try {
        child.kill('SIGKILL');
      } catch {
      }
    }
    const stagingDirs = new Set();
    for (const [id, entry] of pending) {
      if ((entry.msg.op === 'extract' || entry.msg.op === 'git-extract') && child && child.pid) {
        stagingDirs.add(path.dirname(entry.msg.dest));
        fs.rmSync(
          path.join(
            path.dirname(entry.msg.dest),
            `.npm-reflink-x-${child.pid}-${id}-${path.basename(entry.msg.dest)}`,
          ),
          { recursive: true, force: true },
        );
      }
    }
    return child && child.pid ? { pid: child.pid, stagingDirs: [...stagingDirs] } : null;
  };

  function markDead(reason) {
    if (!client.dead) {
      client.dead = true;
      debugLog(`extract worker unavailable (${reason}); using npm's extract`);
    }
    if (closed || !child || !child.pid) {
      settlePending();
      return;
    }
    if (exited) {
      return;
    }
    try {
      child.kill('SIGKILL');
    } catch {
    }
  }

  function onData(chunk) {
    buffered += chunk;
    let newline = buffered.indexOf('\n');
    while (newline !== -1) {
      const line = buffered.slice(0, newline);
      buffered = buffered.slice(newline + 1);
      newline = buffered.indexOf('\n');
      let res;
      try {
        res = JSON.parse(line);
      } catch {
        markDead('invalid response');
        return;
      }
      noteStoreRepairs(res);
      if (res && res.checksEntries) {
        hasDeferredWork = true;
      }
      const entry = res && pending.get(res.id);
      if (entry && res.staged && res.ok === undefined) {
        entry.local.claim = res.staged;
        continue;
      }
      if (entry && res.projectIsRead && res.ok === undefined) {
        if (entry.local.onProjectRead) {
          moveToBackground(entry);
          entry.local.onProjectRead();
        }
        continue;
      }
      if (entry) {
        pending.delete(res.id);
        if (!entry.local.background) {
          foregroundPending -= 1;
        }
        clearTimeout(entry.timer);
        entry.resolve(res);
      }
    }
    if (!hasForegroundPending()) {
      setRef(false);
    }
  }

  function moveToBackground(entry) {
    if (!entry.local.background) {
      entry.local.background = true;
      foregroundPending -= 1;
    }
  }

  function hasForegroundPending() {
    return foregroundPending > 0 || (holds > 0 && pending.size > 0);
  }

  client.hold = async (work) => {
    holds += 1;
    if (pending.size > 0) {
      setRef(true);
    }
    try {
      return await work();
    } finally {
      holds -= 1;
      if (!hasForegroundPending()) {
        setRef(false);
      }
    }
  };

  function start() {
    const args = ['worker'];
    if (cacheDir) {
      args.push('--cacache-dir', cacheDir);
    }
    child = spawn(bin, args, {
      stdio: ['pipe', 'pipe', isDebugEnabled() ? 'inherit' : 'ignore'],
      windowsHide: true,
    });
    child.on('error', (err) => markDead(`spawn error ${err && (err.code || err.message)}`));
    child.on('exit', (code, signal) => {
      exited = true;
      markDead(`worker exited with ${signal || code}`);
    });
    child.on('close', () => {
      exited = true;
      closed = true;
      markDead('worker closed');
      settlePending();
    });
    child.stdin.on('error', (err) => markDead(`stdin ${err && (err.code || err.message)}`));
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', onData);
    process.once('exit', () => {
      try {
        const backgroundOnly =
          holds === 0 && foregroundPending === 0 && (pending.size > 0 || hasDeferredWork);
        if (!exited && !backgroundOnly) {
          child.kill();
        }
      } catch {
      }
    });
  }

  function request(msg, local = {}) {
    if (client.dead) {
      return Promise.resolve(null);
    }
    try {
      if (!child) {
        start();
      }
    } catch (err) {
      markDead(`spawn threw ${err && err.message}`);
      return Promise.resolve(null);
    }
    const id = nextId;
    nextId += 1;
    return new Promise((resolve) => {
      const timer = setTimeout(
        () => markDead(`request ${id} timed out after ${timeoutMs}ms`),
        timeoutMs,
      );
      if (typeof timer.unref === 'function') {
        timer.unref();
      }
      const background = Boolean(local && local.background);
      pending.set(id, { resolve, timer, msg, local: { ...local, background } });
      if (!background) {
        foregroundPending += 1;
      }
      if (msg.op === 'packument-index') {
        hasDeferredWork = true;
      }
      setRef(hasForegroundPending());
      try {
        child.stdin.write(`${JSON.stringify({ id, ...msg })}\n`);
      } catch (err) {
        markDead(`write failed ${err && err.message}`);
      }
    });
  }

  return client;
}
