const PACK_WARNING_TITLES = new Set(['gitignore-fallback']);

let packWarningScope = null;

function collectPackWarnings(run) {
  if (!packWarningScope) {
    const { AsyncLocalStorage } = require('node:async_hooks');
    const scope = new AsyncLocalStorage();
    process.on('log', (level, ...args) => {
      const warnings = scope.getStore();
      if (warnings && level === 'warn' && PACK_WARNING_TITLES.has(args[0])) {
        warnings.push(args.map(String));
      }
    });
    packWarningScope = scope;
  }
  const warnings = [];
  return packWarningScope.run(warnings, run).then((value) => ({ value, warnings }));
}

function packWarningsOf(answer) {
  const warnings = answer && Array.isArray(answer.packWarnings) ? answer.packWarnings : [];
  return warnings.filter(
    (args) =>
      Array.isArray(args) && args.length > 0 && args.every((arg) => typeof arg === 'string'),
  );
}
