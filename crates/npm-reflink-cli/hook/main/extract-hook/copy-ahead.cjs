const MAY_LINK_A_FOLDER = /"workspaces"|"(?:file|link):/;

function copyFilesAheadOfPrepare(x) {
  const { fs, path, npmConfig, npmVersion } = x;
  if (
    !npmConfig ||
    Number.parseInt(npmVersion, 10) >= FIRST_NPM_MAJOR_IGNORING_PREPARE ||
    process.env.NPM_REFLINK_HARDLINKS === '0'
  ) {
    return;
  }
  const { command } = parseNpmCommand(process.argv.slice(2)) || {};
  if (command !== 'install' && command !== 'rebuild') {
    return;
  }
  const runsPrepareAnyway = (config) => {
    const isOn = (key) => Boolean(config.get(key));
    const namesPackages = config.parsedArgv && config.parsedArgv.remain.length > 1;
    const workspaces = config.get('workspace');
    return (
      isOn('ignore-scripts') &&
      isOn('bin-links') &&
      !['global', 'dry-run', 'package-lock-only'].some(isOn) &&
      !(command === 'rebuild' && namesPackages) &&
      config.get('workspaces') !== false &&
      !(Array.isArray(workspaces) && workspaces.length > 0)
    );
  };
  npmConfig.onLoad = () => {
    npmConfig.onLoad = null;
    try {
      const { config } = npmConfig;
      if (!runsPrepareAnyway(config)) {
        return;
      }
      const cwd = path.resolve(config.localPrefix);
      if (
        !fs.lstatSync(path.join(cwd, 'node_modules')).isDirectory() ||
        !MAY_LINK_A_FOLDER.test(fs.readFileSync(path.join(cwd, 'package.json'), 'utf8'))
      ) {
        return;
      }
      const { cache, umask } = config.flat;
      x.ensureClient({ cache })
        .request(
          { op: 'copy-ahead', cwd, umask: typeof umask === 'number' ? umask : undefined },
          { background: true, timeoutMs: GIVE_OWN_FILES_TIMEOUT_MS },
        )
        .catch(() => {});
    } catch (err) {
      debugLog(`own files: not copied ahead: ${err && err.message}`);
    }
  };
}
