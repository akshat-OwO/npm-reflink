const storeRepairs = { seen: new Set(), pending: [], awaitingNpm: false };

const MOST_REPAIRS_WARNED_ONE_BY_ONE = 3;

function storeRepairToWarn({ package: name, integrity, damage, project }) {
  const parsed = parseNpmCommand(process.argv.slice(2));
  const reinstalls = parsed && parsed.command === 'ci' && project === process.cwd();
  return {
    integrity,
    what: name || integrity,
    damage,
    project: reinstalls || typeof project !== 'string' ? null : project,
  };
}

function storeRepairMessages(repairs) {
  if (repairs.length > MOST_REPAIRS_WARNED_ONE_BY_ONE) {
    return [manyStoreRepairsMessage(repairs)];
  }
  return repairs.map(({ what, damage, project }) => {
    const message = `discarded a damaged Package Store copy of ${what}: ${damage}`;
    return project === null
      ? message
      : `${message}. The last install in ${project} used it, so run \`npm ci\` there`;
  });
}

function manyStoreRepairsMessage(repairs) {
  const path = require('node:path');
  const packages = [...new Map(repairs.map((repair) => [repair.integrity, repair.what])).values()];
  const named = packages.splice(0, MOST_REPAIRS_WARNED_ONE_BY_ONE).join(', ');
  const more = packages.length > 0 ? ` and ${packages.length} more` : '';
  const sentences = [`discarded damaged Package Store copies of ${named}${more}`];
  const projects = [...new Set(repairs.map(({ project }) => project).filter(Boolean))];
  if (projects.length === 1) {
    sentences.push(`The last install in ${projects[0]} used them, so run \`npm ci\` there`);
  } else if (projects.length > 1) {
    sentences.push(`Installs in ${projects.join(', ')} used them, so run \`npm ci\` in each`);
  }
  const store = storeRootOf(path);
  if (store) {
    sentences.push(`${path.join(store, 'v2', 'repairs')} lists them all`);
  }
  return sentences.join('. ');
}

function noteStoreRepairs(answer) {
  if (!answer || !Array.isArray(answer.repaired)) {
    return;
  }
  for (const repair of answer.repaired) {
    if (!repair || typeof repair.integrity !== 'string' || typeof repair.damage !== 'string') {
      continue;
    }
    const key = JSON.stringify([repair.integrity, repair.project]);
    if (storeRepairs.seen.has(key)) {
      continue;
    }
    storeRepairs.seen.add(key);
    storeRepairs.pending.push(storeRepairToWarn(repair));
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
  for (const message of storeRepairMessages(storeRepairs.pending.splice(0))) {
    warn(stripControl(message));
  }
}
