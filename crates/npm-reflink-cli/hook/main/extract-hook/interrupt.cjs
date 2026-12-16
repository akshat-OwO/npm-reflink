function interruptReifyAtOnce(x) {
  const { npmDir, fs, path, startedAt } = x;
  let Arborist;
  try {
    Arborist = require(require.resolve('@npmcli/arborist', { paths: [npmDir] }));
  } catch {
    return;
  }
  const proto = Arborist && Arborist.prototype;
  const steps = [
    ['retireShallowNodes', false],
    ['createSparseTree', true],
    ['unpackNewModules', true],
    ['moveBackRetiredUnchanged', false],
    ['build', false],
    ['rollbackRetireShallowNodes', null],
    ['rollbackCreateSparseTree', null],
    ['rollbackMoveBackRetiredUnchanged', null],
    ['removeTrash', null],
  ].map(([name, undoable]) => [Symbol.for(name), undoable]);
  if (!proto || steps.some(([sym]) => typeof proto[sym] !== 'function')) {
    debugLog('interrupt: unsupported Arborist reify steps');
    return;
  }
  let active = null;
  const renamePath = Symbol.for('renamePath');
  let moves = new Map();
  let recording = false;
  if (typeof proto[renamePath] === 'function') {
    const originalRename = proto[renamePath];
    proto[renamePath] = function npmReflinkRenamePath(from, to, ...rest) {
      if (recording && typeof from === 'string' && typeof to === 'string' && !moves.has(from)) {
        moves.set(from, to);
      }
      return originalRename.call(this, from, to, ...rest);
    };
  } else {
    for (const step of steps) {
      if (step[1]) {
        step[1] = false;
      }
    }
  }
  const retireStep = Symbol.for('retireShallowNodes');
  for (const [sym, undoable] of steps) {
    const original = proto[sym];
    proto[sym] = function npmReflinkReifyStep(...args) {
      active = undoable === null || this.options.global ? null : { arb: this, undoable };
      if (sym === retireStep) {
        moves = new Map();
      }
      recording = Boolean(active) && (sym === retireStep || undoable === true);
      return original.apply(this, args);
    };
  }
  const originalReify = proto.reify;
  proto.reify = function npmReflinkInterruptibleReify(...args) {
    return Promise.resolve(originalReify.apply(this, args)).finally(() => {
      active = null;
    });
  };
  Object.assign(proto.reify, { npmReflinkReifyHook: true });

  const originalEmit = process.emit;
  process.emit = function npmReflinkInterruptReify(event, ...args) {
    if (active && Object.hasOwn(INTERRUPT_SIGNALS, event)) {
      const { arb, undoable } = active;
      active = null;
      x.reifyInterrupted = Object.assign(new Error('process terminated'), { signal: event });
      let undone = null;
      if (undoable) {
        try {
          const worker = x.client ? x.client.abandon() : null;
          undone = undoInterruptedReify(fs, path, arb, moves, worker);
        } catch (err) {
          debugLog(`interrupt: undo failed: ${err && err.message}`);
        }
      }
      debugLog(
        `interrupted by ${event}: ${
          undone === null
            ? "Arborist's rollback runs"
            : `reify undone${undone ? '' : ' (incomplete)'}`
        }`,
      );
      const ci = process.env.npm_command === 'ci';
      writeInterrupted(
        startedAt,
        undone === false
          ? `node_modules may be incomplete; run npm ${ci ? 'ci' : 'install'} again`
          : ci
            ? 'npm ci had emptied node_modules; run npm ci again'
            : undone
              ? 'node_modules left as it was before this install'
              : 'npm is rolling node_modules back',
        {
          color:
            typeof arb.options.logColor === 'boolean'
              ? arb.options.logColor
              : !['', 'false'].includes(process.env.npm_config_color),
          silent:
            typeof arb.options.silent === 'boolean'
              ? arb.options.silent
              : process.env.npm_config_loglevel === 'silent',
        },
      );
      if (undone !== null) {
        for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
          process.removeAllListeners(signal);
        }
        try {
          process.kill(process.pid, event);
        } catch {
          process.exit(INTERRUPT_SIGNALS[event]);
        }
        return true;
      }
    }
    return originalEmit.call(this, event, ...args);
  };
}
