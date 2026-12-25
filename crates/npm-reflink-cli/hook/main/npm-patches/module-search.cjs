const MODULE_EXTENSIONS = ['.js', '.json', '.node'];
const IS_FILE = 1;
const IS_FOLDER = 2;
const IS_OTHER = 3;

let npmModuleSearchOn = false;

function isNodesOwnLoaderFunction(Module, name, call) {
  const probe = new Error();
  const limit = Error.stackTraceLimit;
  Error.stackTraceLimit = 3;
  const stop = () => {
    Error.captureStackTrace(probe);
    throw probe;
  };
  try {
    call(Module[name], new Proxy([], { get: stop, has: stop }));
  } catch (err) {
    if (err !== probe) {
      return false;
    }
  } finally {
    Error.stackTraceLimit = limit;
  }
  const frames = String(probe.stack)
    .split('\n')
    .filter((line) => /^ +at /.test(line))
    .slice(1, 3);
  return (
    frames.length === 2 &&
    frames[0].includes(name) &&
    frames[0].includes('node:internal/modules/cjs/loader') &&
    frames[1].includes(call.name)
  );
}

function isNodesOwnSearch(Module) {
  return isNodesOwnLoaderFunction(Module, '_findPath', function probeSearch(search, probe) {
    search.call(Module, 'npm-reflink-probe', probe, false);
  });
}

function npmMayReplaceItself(npmDir) {
  const { env } = process;
  return (
    npmDir.startsWith(`${process.cwd()}/`) ||
    Boolean(env.npm_config_global || env.npm_config_location) ||
    process.argv.slice(2).some((arg) => /^(?:-[a-z]*g|--g|--loc)/i.test(arg))
  );
}

function listNpmFolders(fs, root) {
  const folders = new Map();
  const list = (dir) => {
    let entries = folders.get(dir);
    if (entries !== undefined) {
      return entries;
    }
    entries = null;
    if (dir === root || kindOf(dir) === IS_FOLDER) {
      try {
        entries = new Map();
        for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
          const kind = entry.isFile() ? IS_FILE : entry.isDirectory() ? IS_FOLDER : IS_OTHER;
          entries.set(entry.name, kind);
        }
      } catch {
        entries = null;
      }
    }
    folders.set(dir, entries);
    return entries;
  };
  const kindOf = (file) => {
    const cut = file.lastIndexOf('/');
    const entries = list(file.slice(0, cut));
    return (entries !== null && entries.get(file.slice(cut + 1))) || 0;
  };
  return { list, kindOf };
}

function searchBesideAFile({ list, kindOf }, root, request, dir) {
  let at = dir;
  let rest = request;
  for (;;) {
    if (rest.startsWith('./')) {
      rest = rest.slice(2);
    } else if (rest.startsWith('../')) {
      rest = rest.slice(3);
      at = at.slice(0, at.lastIndexOf('/'));
    } else {
      break;
    }
  }
  const isPlain = rest && !/\/$|\.$|\.\/|\/\//.test(rest);
  if (!isPlain || (at !== root && !at.startsWith(`${root}/`))) {
    return null;
  }
  const base = `${at}/${rest}`;
  const kind = kindOf(base);
  if (kind === IS_FILE) {
    return base;
  }
  if (kind === IS_OTHER || list(base.slice(0, base.lastIndexOf('/'))) === null) {
    return null;
  }
  const extension = MODULE_EXTENSIONS.find((ext) => kindOf(base + ext) !== 0);
  return extension && kindOf(base + extension) === IS_FILE ? base + extension : null;
}

function mayHoldPackage({ list, kindOf }, dir, name) {
  const named = (file) => kindOf(file) !== 0 || MODULE_EXTENSIONS.some((ext) => kindOf(file + ext));
  if (name[0] === '@') {
    const scope = `${dir}/${name.slice(0, name.indexOf('/'))}`;
    if (kindOf(scope) === 0) {
      return false;
    }
    return list(scope) === null || named(`${dir}/${name}`);
  }
  return named(`${dir}/${name}`);
}

function searchPackageFolders(folders, root, request, dirs, searchOne) {
  const slash = request.indexOf('/', request[0] === '@' ? request.indexOf('/') + 1 : 0);
  const name = slash === -1 ? request : request.slice(0, slash);
  for (const dir of dirs) {
    if (!dir.startsWith(`${root}/`)) {
      return null;
    }
    if (folders.kindOf(dir) === 0) {
      if (folders.list(dir.slice(0, dir.lastIndexOf('/'))) === null) {
        return null;
      }
      continue;
    }
    if (folders.list(dir) === null) {
      return null;
    }
    if (mayHoldPackage(folders, dir, name)) {
      return searchOne(dir);
    }
  }
  return null;
}

function findNpmModulesFaster(npmDir) {
  if (npmModuleSearchOn) {
    return;
  }
  npmModuleSearchOn = true;
  const Module = require('node:module');
  const search = Module._findPath;
  if (
    process.platform === 'win32' ||
    typeof search !== 'function' ||
    npmMayReplaceItself(npmDir) ||
    !isNodesOwnSearch(Module)
  ) {
    debugLog("npm's modules are found by Node's own search");
    return;
  }
  const folders = listNpmFolders(require('node:fs'), npmDir);
  const found = new Map();
  let usualConditions;
  let asked = 0;
  let answered = 0;
  Module._findPath = function npmReflinkFindPath(request, dirs, isMain, conditions) {
    asked += 1;
    if (
      isMain ||
      !request ||
      request[0] === '/' ||
      !Array.isArray(dirs) ||
      dirs.length === 0 ||
      Object.keys(Module._extensions).length !== MODULE_EXTENSIONS.length
    ) {
      return search.apply(this, arguments);
    }
    usualConditions ??= conditions;
    if (conditions !== usualConditions) {
      return search.apply(this, arguments);
    }
    let file = null;
    if (request[0] === '.') {
      file = dirs.length === 1 ? searchBesideAFile(folders, npmDir, request, dirs[0]) : null;
    } else {
      file = searchPackageFolders(folders, npmDir, request, dirs, (dir) => {
        const key = `${dir}\0${request}`;
        if (!found.has(key)) {
          found.set(key, search.call(this, request, [dir], isMain, conditions) || null);
        }
        return found.get(key);
      });
    }
    if (file === null) {
      return search.apply(this, arguments);
    }
    answered += 1;
    return file;
  };
  if (isDebugEnabled()) {
    process.once('exit', () => {
      debugLog(`npm's modules: found ${answered} of ${asked} without Node's search`);
    });
  }
}
