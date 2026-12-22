const storeRepairs = { seen: new Set(), pending: [], awaitingNpm: false };

function storeRepairMessage(repair) {
  const what = repair.package || repair.integrity;
  const message = `discarded a damaged Package Store copy of ${what}: ${repair.damage}`;
  const parsed = parseNpmCommand(process.argv.slice(2));
  const reinstalls = parsed && parsed.command === 'ci' && repair.project === process.cwd();
  return reinstalls || typeof repair.project !== 'string'
    ? message
    : `${message}. The last install in ${repair.project} used it, so run \`npm ci\` there`;
}

function noteStoreRepairs(answer) {
  if (!answer || !Array.isArray(answer.repaired)) {
    return;
  }
  for (const repair of answer.repaired) {
    if (
      !repair ||
      typeof repair.integrity !== 'string' ||
      typeof repair.damage !== 'string' ||
      storeRepairs.seen.has(repair.integrity)
    ) {
      continue;
    }
    storeRepairs.seen.add(repair.integrity);
    storeRepairs.pending.push(stripControl(storeRepairMessage(repair)));
  }
  if (storeRepairs.pending.length === 0) {
    return;
  }
  const toNpm = () => {
    flushStoreRepairs((message) => process.emit('log', 'warn', 'npm-reflink', message));
  };
  if (process.listenerCount('log') > 0) {
    toNpm();
  } else if (!storeRepairs.awaitingNpm) {
    storeRepairs.awaitingNpm = true;
    const onListener = (event) => {
      if (event === 'log') {
        process.removeListener('newListener', onListener);
        setImmediate(toNpm);
      }
    };
    process.on('newListener', onListener);
  }
}

function flushStoreRepairs(warn) {
  for (const message of storeRepairs.pending.splice(0)) {
    warn(message);
  }
}
