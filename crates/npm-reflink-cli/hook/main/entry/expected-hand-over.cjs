const REMEMBERED_PROJECTS = 32;

function handOversFile(path) {
  const store = storeRootOf(path);
  return store && path.join(store, 'v2', 'hand-overs.json');
}

function readHandOvers({ fs, path }) {
  try {
    const known = JSON.parse(fs.readFileSync(handOversFile(path), 'utf8'));
    return isPlainJsonObject(known) ? known : {};
  } catch {
    return {};
  }
}

function projectState({ fs, path, cwd, npmVersion, parsed }) {
  const sizes = ['package.json', 'package-lock.json', 'npm-shrinkwrap.json', '.npmrc'].map(
    (name) => {
      const stat = fs.statSync(path.join(cwd, name), { throwIfNoEntry: false });
      return stat ? stat.size : null;
    },
  );
  return JSON.stringify([HOOK_VERSION, npmVersion, parsed.command, parsed.rest, sizes]);
}

function expectsHandOver(h) {
  const os = require('node:os');
  const cores = os.availableParallelism ? os.availableParallelism() : os.cpus().length;
  if (cores < 2) {
    return false;
  }
  const state = readHandOvers(h)[h.cwd];
  return state !== undefined && state === projectState(h);
}

function writeHandOvers({ fs, path }, projects) {
  const file = handOversFile(path);
  const temp = `${file}.tmp-${process.pid}`;
  try {
    fs.writeFileSync(temp, JSON.stringify(Object.fromEntries(projects)), { mode: 0o600 });
    fs.renameSync(temp, file);
  } catch {
    fs.rmSync(temp, { force: true });
  }
}

function rememberHandOver(h, expected) {
  const before = expected ? projectState(h) : undefined;
  process.once('exit', (code) => {
    try {
      const known = readHandOvers(h);
      const state = before && code === 0 && projectState(h) === before ? before : undefined;
      if (known[h.cwd] === state) {
        return;
      }
      const projects = Object.entries(known).filter(([cwd]) => cwd !== h.cwd);
      if (state) {
        projects.push([h.cwd, state]);
      }
      writeHandOvers(h, projects.slice(-REMEMBERED_PROJECTS));
    } catch (err) {
      debugLog(`hand-over not remembered (${err && err.message})`);
    }
  });
}
