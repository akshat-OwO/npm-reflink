const STREAM_INGEST_BYTES = 1024 * 1024;

const fastPathFailed = new Set();

const failedGitPreparations = new Map();

const unrecordedGitPreparations = new Map();

function leaveGitPreparation(left, resolved, outcome) {
  left.set(resolved, [...(left.get(resolved) || []), outcome]);
}

function takeGitPreparation(left, resolved) {
  const [outcome = null, ...rest] = left.get(resolved) || [];
  if (rest.length > 0) {
    left.set(resolved, rest);
  } else {
    left.delete(resolved);
  }
  return outcome;
}

async function ciTreeDirs(path, npmDir, projectDir) {
  const getWorkspaces = require(path.join(npmDir, 'lib', 'utils', 'get-workspaces.js'));
  const workspaces = await getWorkspaces([], { path: projectDir, includeWorkspaceRoot: true });
  return [...new Set([projectDir, ...workspaces.values()])];
}

function storeRootOf(path) {
  const env = process.env.NPM_REFLINK_DIR;
  const home = process.env.HOME || (process.platform === 'win32' ? process.env.USERPROFILE : '');
  return env ? path.resolve(env) : home ? path.join(home, '.npm-reflink') : null;
}

const TREE_ASIDE_PREFIX = '.npm-reflink-old-node_modules-';

function dropRecord(fs, record) {
  if (!record) {
    return;
  }
  try {
    fs.rmSync(record, { force: true });
  } catch {
  }
}

function moveTreesAside(fs, path, dirs) {
  const store = storeRootOf(path);
  if (!store) {
    throw new Error('no Package Store to record the move in');
  }
  const records = path.join(store, 'v2', 'aside');
  const moved = [];
  try {
    for (const dir of dirs) {
      const target = path.join(dir, 'node_modules');
      let st;
      try {
        st = fs.lstatSync(target);
      } catch {
        continue;
      }
      if (!st.isDirectory()) {
        throw new Error(`${target} is not a directory`);
      }
      if (fs.readdirSync(target).length === 0) {
        continue;
      }
      const suffix = `${process.pid}-${require('node:crypto').randomBytes(4).toString('hex')}`;
      const aside = path.join(dir, `${TREE_ASIDE_PREFIX}${suffix}`);
      const record = path.join(records, `${suffix}.json`);
      fs.mkdirSync(records, { recursive: true });
      fs.writeFileSync(record, JSON.stringify({ pid: process.pid, target, aside }));
      try {
        fs.renameSync(target, aside);
      } catch (err) {
        dropRecord(fs, record);
        throw err;
      }
      const tree = { target, aside, record, created: false };
      moved.push(tree);
      fs.mkdirSync(target, { mode: st.mode & 0o7777 });
      tree.created = true;
    }
  } catch (err) {
    putTreesBack(fs, moved);
    throw err;
  }
  return moved;
}

function putTreesBack(fs, trees) {
  for (const { target, aside, record, created } of [...trees].reverse()) {
    try {
      if (created) {
        fs.rmdirSync(target);
      }
      fs.renameSync(aside, target);
    } catch (err) {
      process.stderr.write(
        `npm-reflink: could not put the previous ${target} back` +
          ` (${err && (err.code || err.message)}); it is at ${aside}` +
          `\n`,
      );
      continue;
    }
    dropRecord(fs, record);
  }
}

function ownedStagingPath(path, cwd, rel, pid, tag) {
  if (typeof rel !== 'string' || rel.length === 0 || rel.length > 4096 || !pid || !tag) {
    return null;
  }
  const parts = rel.split('/');
  const plain = (part) =>
    part !== '' &&
    part !== '.' &&
    part !== '..' &&
    !/[\\\0]/.test(part) &&
    !(process.platform === 'win32' && part.includes(':'));
  if (!parts.every(plain)) {
    return null;
  }
  const name = parts[parts.length - 1];
  const marker = `.npm-reflink-tmp-${pid}-${tag}`;
  const at = name.indexOf(marker);
  if (at <= 0 || !/^(?:-[0-9]+)?$/.test(name.slice(at + marker.length))) {
    return null;
  }
  const root = path.resolve(cwd);
  const abs = path.resolve(root, ...parts);
  const back = path.relative(root, abs);
  if (!back || back === '..' || back.startsWith('..' + path.sep) || path.isAbsolute(back)) {
    return null;
  }
  return abs;
}

function reclaimStaging(fs, path, announced, bin, label) {
  const left = [];
  for (const abs of announced) {
    try {
      if (fs.lstatSync(abs).isDirectory()) {
        left.push({ aside: abs, record: null });
      }
    } catch {
    }
  }
  announced.clear();
  if (left.length > 0) {
    debugLog(`${label}: removing ${left.length} staging trees the run left behind`);
    discardTrees(fs, path, left, bin);
  }
  return left.length;
}

function discardTrees(fs, path, trees, bin) {
  if (trees.length === 0) {
    return;
  }
  const store = storeRootOf(path);
  const removeHere = (dir) => {
    try {
      fs.rmSync(dir, { recursive: true, force: true });
      return true;
    } catch {
      const writable = (p) => {
        const st = fs.lstatSync(p);
        if (st.isDirectory()) {
          fs.chmodSync(p, (st.mode & 0o7777) | 0o700);
          for (const name of fs.readdirSync(p)) {
            writable(path.join(p, name));
          }
        }
      };
      try {
        writable(dir);
        fs.rmSync(dir, { recursive: true, force: true });
        return true;
      } catch (err) {
        process.stderr.write(
          `npm-reflink: could not delete the previous node_modules at` +
            ` ${dir} (${err && (err.code || err.message)})\n`,
        );
        return false;
      }
    }
  };
  const parked = [];
  for (const { aside, record } of trees) {
    const name = `.tmp-del-${process.pid}-${require('node:crypto').randomBytes(6).toString('hex')}`;
    let gone;
    try {
      if (!store) {
        throw new Error('no Package Store');
      }
      const trash = path.join(store, 'v2', 'trash');
      fs.mkdirSync(trash, { recursive: true });
      fs.renameSync(aside, path.join(trash, name));
      parked.push(name);
      gone = true;
    } catch {
      gone = removeHere(aside);
    }
    if (gone) {
      dropRecord(fs, record);
    }
  }
  if (parked.length === 0) {
    return;
  }
  try {
    const { spawn } = require('node:child_process');
    incHookCounter('spawn_reap_trash');
    const child = spawn(bin, ['reap-trash', '--store-dir', store, '--', ...parked], {
      cwd: store,
      detached: true,
      stdio: 'ignore',
      windowsHide: true,
    });
    child.on('error', () => {
      for (const name of parked) {
        removeHere(path.join(store, 'v2', 'trash', name));
      }
    });
    child.unref();
  } catch {
    for (const name of parked) {
      removeHere(path.join(store, 'v2', 'trash', name));
    }
  }
}

function retireTreesAside(fs, path, bin) {
  const store = storeRootOf(path);
  if (!store) {
    return 0;
  }
  const records = path.join(store, 'v2', 'aside');
  let names;
  try {
    names = fs.readdirSync(records);
  } catch {
    return 0;
  }
  const stale = [];
  for (const name of names) {
    if (!name.endsWith('.json')) {
      continue;
    }
    const record = path.join(records, name);
    let entry;
    try {
      entry = JSON.parse(fs.readFileSync(record, 'utf8'));
    } catch {
      continue;
    }
    if (!entry || !Number.isInteger(entry.pid) || typeof entry.aside !== 'string') {
      continue;
    }
    let alive = true;
    try {
      process.kill(entry.pid, 0);
    } catch (err) {
      alive = Boolean(err && err.code === 'EPERM');
    }
    if (alive) {
      continue;
    }
    if (!path.basename(entry.aside).startsWith(TREE_ASIDE_PREFIX)) {
      dropRecord(fs, record);
      continue;
    }
    try {
      fs.lstatSync(entry.aside);
    } catch (err) {
      if (err && err.code === 'ENOENT') {
        dropRecord(fs, record);
      }
      continue;
    }
    stale.push({ aside: entry.aside, record });
  }
  discardTrees(fs, path, stale, bin);
  return stale.length;
}
