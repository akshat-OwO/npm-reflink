const INSTALL_COMMANDS = new Set(['install', 'i', 'add']);

function mayNamePackages({ command, rest }) {
  return (
    command === 'install' &&
    rest.some(
      (arg, i) =>
        !arg.startsWith('-') &&
        !VALUE_TAKING_PRE_FLAGS.has(rest[i - 1]) &&
        !['true', 'false', 'null'].includes(arg),
    )
  );
}

function packagesToAdd(parsed, npmDir) {
  if (!mayNamePackages(parsed)) {
    return [];
  }
  fillNpmCompileCache(npmDir);
  laterPart().findNpmModulesFaster(npmDir);
  try {
    const { config } = createNpmConfig(require('node:path'), npmDir, process.env);
    config.loadDefaults();
    config.loadCLI();
    const [command, ...packages] = config.parsedArgv.remain;
    return INSTALL_COMMANDS.has(command) ? packages : [];
  } catch (err) {
    debugLog(`npm's arguments left to the binary: ${err && err.message}`);
    return [];
  }
}

function isBinaryOfThisHook(fs, bin) {
  const found = fs.statSync(bin, { throwIfNoEntry: false });
  const isRecorded = () => bin === RECORDED_BIN && found.size === RECORDED_BIN_SIZE;
  return found !== undefined && (Boolean(process.env.NPM_REFLINK_BIN) || isRecorded());
}
