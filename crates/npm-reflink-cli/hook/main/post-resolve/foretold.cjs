function isFileAsStamped(fs, file, stamp) {
  const stat = fs.statSync(file, { bigint: true, throwIfNoEntry: false });
  return (
    stat !== undefined &&
    isPlainJsonObject(stamp) &&
    stat.size === BigInt(stamp.size) &&
    String(stat.mtimeNs) === stamp.mtimeNs
  );
}

function sameLocations(foretold, found) {
  if (!Array.isArray(foretold) || foretold.length !== found.length) {
    return false;
  }
  const locations = new Set(found);
  return foretold.every((location) => locations.has(location));
}

function sameFacts(foretold, facts) {
  return Object.keys(facts).every(
    (name) =>
      (name === 'skipped' || name === 'unsupported') && sameLocations(foretold[name], facts[name]),
  );
}

function printForetoldStatus(result) {
  if (isDebugEnabled()) {
    process.stderr.write(`[npm-reflink] fast-path status=${result.status} from the first run\n`);
  }
}

function isAsFirstRunSaw(fs, path, root, foretold) {
  const saw = { ...foretold.folders };
  saw['package-lock.json'] = foretold.lockfile;
  saw['node_modules/.package-lock.json'] = foretold.hiddenLockfile;
  return Object.entries(saw).every(([file, stamp]) =>
    isFileAsStamped(fs, path.join(root, file), stamp),
  );
}

function postResolveForetold({ fs, path, postResolve }, { root, lockJson, facts }) {
  const foretold = postResolve.ifUnchanged;
  if (!foretold) {
    return null;
  }
  try {
    if (
      sameFacts(foretold, facts) &&
      fs.readFileSync(path.join(root, 'package-lock.json'), 'utf8') === lockJson &&
      isAsFirstRunSaw(fs, path, root, foretold)
    ) {
      printForetoldStatus(foretold.result);
      return foretold.result;
    }
  } catch (err) {
    debugLog(`post-resolve fast-path: the first run's answer is unusable (${err && err.message})`);
  }
  return null;
}
