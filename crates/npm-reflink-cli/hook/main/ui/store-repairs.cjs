const storeRepairs = { seen: new Set(), pending: [], armed: false };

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
  if (process.listenerCount('log') > 0) {
    flushStoreRepairs((message) => process.emit('log', 'warn', 'npm-reflink', message));
    return;
  }
  if (!storeRepairs.armed) {
    storeRepairs.armed = true;
    process.once('exit', () => {
      if (showsWarnings(process.env.npm_config_loglevel || 'notice')) {
        flushStoreRepairs((message) => {
          process.stderr.write(`${warnPrefix('npm-reflink', false).join(' ')} ${message}\n`);
        });
      }
    });
  }
}

function flushStoreRepairs(warn) {
  for (const message of storeRepairs.pending.splice(0)) {
    warn(message);
  }
}
