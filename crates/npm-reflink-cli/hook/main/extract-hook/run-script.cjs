async function hasLifecycleCommand(rsPath, options) {
  if (options.cmd) {
    return true;
  }
  const fromRunScript = require('node:module').createRequire(rsPath);
  const pkg =
    options.pkg || (await fromRunScript('@npmcli/package-json').normalize(options.path)).content;
  const scripts = pkg.scripts || {};
  if (scripts[options.event]) {
    return true;
  }
  return (
    options.event === 'install' &&
    !scripts.preinstall &&
    pkg.gypfile !== false &&
    fromRunScript('@npmcli/node-gyp').isNodeGypPackage(options.path)
  );
}

function patchRunScript(x) {
  const { npmDir, arboristLib, path, npmConfig, isolateTreeOnce, rebuildUnloaded } = x;
  let arboristRunScript = null;
  const rsPaths = new Set();
  try {
    rsPaths.add(require.resolve('@npmcli/run-script', { paths: [npmDir] }));
  } catch {
  }
  try {
    if (arboristLib) {
      arboristRunScript = require.resolve('@npmcli/run-script', {
        paths: [path.join(arboristLib, 'arborist')],
      });
      rsPaths.add(arboristRunScript);
    }
  } catch {
  }
  let arboristWrapped = false;
  for (const rsPath of rsPaths) {
    let originalRunScript;
    try {
      originalRunScript = require(rsPath);
    } catch {
      continue;
    }
    if (typeof originalRunScript !== 'function') {
      continue;
    }
    if (originalRunScript.npmReflinkRunScriptHook) {
      arboristWrapped = arboristWrapped || rsPath === arboristRunScript;
      continue;
    }
    const wrappedRunScript = async function npmReflinkRunScript(options = {}) {
      if (preparesAheadOfNpm()) {
        return originalRunScript.call(this, options);
      }
      await x.buildsRead;
      const build = x.activeBuild;
      const dir =
        build && options && typeof options.path === 'string' ? path.resolve(options.path) : null;
      const buildEvent = Boolean(dir) && BUILD_SCRIPT_EVENTS.includes(options.event);
      if (buildEvent && build.hitDirs.has(dir)) {
        build.ran(dir, options.event);
        return { code: 0, signal: null };
      }
      let packageIsolation = null;
      let linkScript = false;
      try {
        const cfg = npmConfig && npmConfig.config;
        const getCfg = (key) => (cfg && typeof cfg.get === 'function' ? cfg.get(key) : undefined);
        const isDry = Boolean(
          getCfg('dry-run') || getCfg('package-lock-only') || getCfg('global'),
        );
        if (!isDry) {
          const prefix = path.resolve(
            (cfg && typeof cfg.localPrefix === 'string' && cfg.localPrefix) ||
              (typeof options.path === 'string' && options.path) ||
              process.cwd(),
          );
          const cache = getCfg('cache');
          const isolationOpts = {
            cache: typeof cache === 'string' ? path.join(cache, '_cacache') : null,
            umask: getCfg('umask'),
            ignoreScripts: Boolean(getCfg('ignore-scripts')),
          };
          const isForProject =
            typeof options.path === 'string' &&
            path.resolve(options.path) === prefix &&
            !options.cmd &&
            ROOT_LIFECYCLE_EVENTS.includes(options.event);
          if (!isForProject || (await x.needsMutableForProjectScripts(isolationOpts))) {
            if (typeof options.path === 'string') {
              packageIsolation = { prefix, isolationOpts };
            }
            await isolateTreeOnce(prefix, isolationOpts);
          }
          if (x.isScriptOfLink(options, isolationOpts.ignoreScripts)) {
            linkScript = true;
            if (!packageIsolation && typeof options.path === 'string') {
              packageIsolation = { prefix, isolationOpts };
            }
            await x.giveOwnFilesToLink(prefix, path.resolve(options.path), isolationOpts);
          }
        }
      } catch (err) {
        debugLog(`isolate-tree before run-script failed: ${err && err.message}`);
      }
      if (packageIsolation) {
        try {
          if (
            x.projectIsolationInterrupted(packageIsolation.prefix, options.path) ||
            (linkScript && x.linkIsolationInterrupted(packageIsolation.prefix, options.path))
          ) {
            if (!(await hasLifecycleCommand(rsPath, options))) {
              return { code: 0, signal: null };
            }
            throw new Error('the npm-reflink worker stopped before whole-tree isolation');
          }
          if (!linkScript) {
            await x.isolateForScripts(
              packageIsolation.prefix,
              [options.path],
              packageIsolation.isolationOpts,
            );
          }
        } catch (err) {
          const detail = err && err.message;
          throw new Error(
            `npm-reflink could not make ${options.path} private before its scripts: ${detail}`,
          );
        }
      }
      if (dir && build.linkDirs.has(dir)) {
        await build.save().catch((err) => debugLog(`build save failed: ${err && err.message}`));
      }
      if (x.reifyInterrupted) {
        throw x.reifyInterrupted;
      }
      const result = await originalRunScript.call(this, options);
      if (buildEvent) {
        build.ran(dir, options.event);
      }
      return result;
    };
    Object.assign(wrappedRunScript, originalRunScript);
    wrappedRunScript.npmReflinkRunScriptHook = true;
    wrappedRunScript.npmReflinkOriginalRunScript = originalRunScript;
    if (require.cache[rsPath]) {
      require.cache[rsPath].exports = wrappedRunScript;
      arboristWrapped = arboristWrapped || rsPath === arboristRunScript;
    }
  }
  return rebuildUnloaded && arboristWrapped;
}
