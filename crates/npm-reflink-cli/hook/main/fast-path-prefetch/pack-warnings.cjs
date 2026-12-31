const PACK_WARNING_TITLES = new Set(['gitignore-fallback']);

let packWarningScope = null;

function preparesAheadOfNpm() {
  const scoped = packWarningScope && packWarningScope.getStore();
  return Boolean(scoped && scoped.aheadOfNpm);
}

function withholdPackWarnings() {
  const originalEmit = process.emit;
  if (originalEmit.npmReflinkWithholds) {
    return;
  }
  const emit = function npmReflinkWithholdPackWarnings(event, level, ...args) {
    if (
      event === 'log' &&
      level === 'warn' &&
      PACK_WARNING_TITLES.has(args[0]) &&
      preparesAheadOfNpm()
    ) {
      packWarningScope.getStore().warnings.push(args.map(String));
      return true;
    }
    return originalEmit.apply(this, arguments);
  };
  emit.npmReflinkWithholds = true;
  process.emit = emit;
}

function collectPackWarnings(run, { aheadOfNpm = false } = {}) {
  if (!packWarningScope) {
    const { AsyncLocalStorage } = require('node:async_hooks');
    const scope = new AsyncLocalStorage();
    process.on('log', (level, ...args) => {
      const scoped = scope.getStore();
      if (scoped && level === 'warn' && PACK_WARNING_TITLES.has(args[0])) {
        scoped.warnings.push(args.map(String));
      }
    });
    packWarningScope = scope;
  }
  if (aheadOfNpm) {
    withholdPackWarnings();
  }
  const warnings = [];
  return packWarningScope
    .run({ warnings, aheadOfNpm }, run)
    .then((value) => ({ value, warnings }));
}

function packWarningsOf(answer) {
  const warnings = answer && Array.isArray(answer.packWarnings) ? answer.packWarnings : [];
  return warnings.filter(
    (args) =>
      Array.isArray(args) && args.length > 0 && args.every((arg) => typeof arg === 'string'),
  );
}
