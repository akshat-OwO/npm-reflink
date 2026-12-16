const HOSTED_GIT_URL_CHARS = /[:/@]/;
const HOSTED_GIT_MAJORS = new Set([7, 8, 9, 10]);

function wrapHostedGitFromUrl(fromUrl) {
  const wrapped = function npmReflinkFromUrl(giturl, opts) {
    if (typeof giturl === 'string' && !HOSTED_GIT_URL_CHARS.test(giturl)) {
      JSON.stringify(opts || {});
      return undefined;
    }
    return fromUrl.apply(this, arguments);
  };
  wrapped.npmReflinkHostedGit = true;
  return wrapped;
}

const SEMVER_RANGE_OPTIONS = [
  Object.freeze({}),
  Object.freeze({ loose: true }),
  Object.freeze({ includePrerelease: true }),
  Object.freeze({ loose: true, includePrerelease: true }),
];
const SEMVER_RANGE_CACHE_MAX = 50000;

function wrapSemverSatisfies(satisfies, Range) {
  const ranges = new Map();
  const wrapped = function npmReflinkSatisfies(version, range, options) {
    if (typeof range !== 'string') {
      return satisfies(version, range, options);
    }
    let flags = 0;
    if (options) {
      flags =
        typeof options !== 'object'
          ? 1
          : (options.loose ? 1 : 0) | (options.includePrerelease ? 2 : 0);
    }
    const key = `${flags}${range}`;
    let parsed = ranges.get(key);
    if (parsed === undefined) {
      try {
        parsed = new Range(range, SEMVER_RANGE_OPTIONS[flags]);
      } catch {
        parsed = null;
      }
      if (ranges.size >= SEMVER_RANGE_CACHE_MAX) {
        ranges.clear();
      }
      ranges.set(key, parsed);
    }
    return parsed === null ? false : parsed.test(version);
  };
  wrapped.npmReflinkSatisfies = true;
  return wrapped;
}

function resolvedMajor(name, base) {
  try {
    const pkg = require(require.resolve(`${name}/package.json`, { paths: [base] }));
    const major = Number.parseInt(String(pkg.version), 10);
    return Number.isInteger(major) ? major : null;
  } catch {
    return null;
  }
}

let resolutionWrappersInstalled = false;
function installResolutionWrappers(path, npmDir) {
  if (resolutionWrappersInstalled) {
    return;
  }
  resolutionWrappersInstalled = true;
  const dirOf = (name, base) => {
    try {
      return path.dirname(require.resolve(`${name}/package.json`, { paths: [base] }));
    } catch {
      return null;
    }
  };
  const bases = new Set([npmDir]);
  for (const name of ['pacote', '@npmcli/arborist', 'npm-pick-manifest', 'npm-package-arg']) {
    const dir = dirOf(name, npmDir);
    if (dir) {
      bases.add(dir);
    }
  }
  for (const name of ['pacote', '@npmcli/arborist', 'npm-pick-manifest']) {
    const dir = dirOf(name, npmDir);
    const npa = dir && dirOf('npm-package-arg', dir);
    if (npa) {
      bases.add(npa);
    }
  }
  const wrapped = { 'hosted-git-info': 0, semver: 0 };
  const wrapEach = (name, majors, wrap) => {
    const seen = new Set();
    for (const base of bases) {
      let modPath;
      try {
        modPath = require.resolve(name, { paths: [base] });
      } catch {
        continue;
      }
      if (seen.has(modPath)) {
        continue;
      }
      seen.add(modPath);
      if (!majors.has(resolvedMajor(name, base))) {
        continue;
      }
      try {
        if (wrap(require(modPath))) {
          wrapped[name] += 1;
        }
      } catch (err) {
        debugLog(`resolution wrappers: ${name}: ${err && err.message}`);
      }
    }
  };
  wrapEach('hosted-git-info', HOSTED_GIT_MAJORS, (hosted) => {
    if (typeof hosted.fromUrl !== 'function' || hosted.fromUrl.npmReflinkHostedGit) {
      return false;
    }
    hosted.fromUrl = wrapHostedGitFromUrl(hosted.fromUrl);
    return true;
  });
  wrapEach('semver', new Set([7]), (semver) => {
    if (
      typeof semver.satisfies !== 'function' ||
      semver.satisfies.npmReflinkSatisfies ||
      typeof semver.Range !== 'function'
    ) {
      return false;
    }
    semver.satisfies = wrapSemverSatisfies(semver.satisfies, semver.Range);
    return true;
  });
  debugLog(
    `resolution wrappers: hosted-git-info=${wrapped['hosted-git-info']} semver=${wrapped.semver}`,
  );
}

function pickCacheKey(wanted, opts) {
  if (!opts || typeof opts !== 'object' || opts.avoid || opts.avoidStrict) {
    return null;
  }
  const tag = (value) =>
    value === undefined
      ? 'u'
      : value === null
        ? 'n'
        : typeof value === 'string'
          ? `s${value}`
          : null;
  const { defaultTag, before, nodeVersion, npmVersion, includeStaged } = opts;
  let beforeKey;
  if (!before) {
    beforeKey = 'f';
  } else if (typeof before === 'string' || typeof before === 'number' || before instanceof Date) {
    beforeKey = `t${+new Date(before)}`;
  } else {
    return null;
  }
  const parts = [tag(wanted), tag(defaultTag), tag(nodeVersion), tag(npmVersion)];
  if (parts.includes(null)) {
    return null;
  }
  parts.push(beforeKey, includeStaged ? '1' : '0');
  return JSON.stringify(parts);
}

function cachePicks(pick) {
  const picks = new WeakMap();
  return function npmReflinkPickManifest(packument, wanted, opts = {}) {
    const key = packument && typeof packument === 'object' ? pickCacheKey(wanted, opts) : null;
    if (key === null) {
      return pick(packument, wanted, opts);
    }
    let byKey = picks.get(packument);
    const known = byKey && byKey.get(key);
    if (known !== undefined) {
      return known;
    }
    const picked = pick(packument, wanted, opts);
    if (picked && typeof picked === 'object') {
      if (!byKey) {
        byKey = new Map();
        picks.set(packument, byKey);
      }
      byKey.set(key, picked);
    }
    return picked;
  };
}
