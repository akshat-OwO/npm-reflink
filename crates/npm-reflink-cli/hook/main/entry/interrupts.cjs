function attachInterrupts(h) {
  const { startedAt } = h;
  const forwardInterrupts = (session) => {
    const onSignal = new Map();
    const stopForwarding = () => {
      for (const [signal, listener] of onSignal) {
        process.removeListener(signal, listener);
      }
    };
    for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
      const listener = () => {
        stopForwarding();
        session.interrupt(signal);
        session.whenExited().then(() => {
          session.reclaim();
          if (process.listenerCount(signal) === 0) {
            try {
              process.kill(process.pid, signal);
            } catch {
              process.exit(INTERRUPT_SIGNALS[signal]);
            }
          }
        });
      };
      onSignal.set(signal, listener);
      process.on(signal, listener);
    }
    return stopForwarding;
  };

  const listenForInterrupt = (answer) => {
    const onSignal = new Map();
    const stopListening = () => {
      for (const [signal, listener] of onSignal) {
        process.removeListener(signal, listener);
      }
    };
    for (const signal of Object.keys(INTERRUPT_SIGNALS)) {
      const listener = () => {
        stopListening();
        writeInterrupted(startedAt, 'node_modules unchanged', {
          color: answer.color !== false,
          silent: Boolean(answer.silent),
        });
        if (process.listenerCount(signal) === 0) {
          try {
            process.kill(process.pid, signal);
          } catch {
            process.exit(INTERRUPT_SIGNALS[signal]);
          }
        }
      };
      onSignal.set(signal, listener);
      process.on(signal, listener);
    }
    return stopListening;
  };
  Object.assign(h, { listenForInterrupt, forwardInterrupts });
}
