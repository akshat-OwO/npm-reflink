const DEPENDENCIES_SCRIPT_EVENTS = ['predependencies', 'dependencies', 'postdependencies'];

async function readRootPackage(npmDir, where) {
  const PackageJson = require(require.resolve('@npmcli/package-json', { paths: [npmDir] }));
  const { content } = await PackageJson.normalize(where);
  return content;
}

async function runDependenciesScripts({ log, runScript, ui }, pkg, options) {
  const scripts = pkg.scripts || {};
  const events = DEPENDENCIES_SCRIPT_EVENTS.filter((event) => Object.hasOwn(scripts, event));
  if (ui) {
    ui.start('Running dependencies scripts', { total: events.length });
  }
  let done = 0;
  for (const event of events) {
    log.info('run', pkg._id, event, scripts[event]);
    if (ui) {
      ui.update({ done, detail: event });
    }
    await runScript({ ...options, event, pkg });
    done += 1;
  }
  if (ui) {
    ui.done(`Ran ${pluralCount(done, 'dependencies script')}`);
  }
}
