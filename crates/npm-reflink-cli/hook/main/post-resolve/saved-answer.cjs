const NPM_ANSWER_FORMAT = 1;

function npmAnswersFolder(path) {
  const store = storeRootOf(path);
  return store && path.join(store, 'v2', 'npm-answers');
}

function npmAnswerFile(path, root, isCi) {
  const folder = npmAnswersFolder(path);
  const name = Buffer.from(blake3Base64(Buffer.from(root)), 'base64').toString('hex');
  return folder && path.join(folder, name + (isCi ? '-ci' : ''));
}

function mayUseNpmAnswer({ ifUnchanged, installsIfConfirmed }) {
  return Boolean(installsIfConfirmed || (ifUnchanged && ifUnchanged.confirmable));
}

function readNpmAnswer(fs, path, root, isCi) {
  const folder = npmAnswersFolder(path);
  if (!folder || !fs.existsSync(folder)) {
    return null;
  }
  try {
    const answer = JSON.parse(fs.readFileSync(npmAnswerFile(path, root, isCi), 'utf8'));
    return answer.format === NPM_ANSWER_FORMAT ? answer : null;
  } catch {
    return null;
  }
}

function savedNpmAnswer(h, isCi) {
  if (process.env.NPM_REFLINK_POST_RESOLVE === '0') {
    return null;
  }
  const answer = readNpmAnswer(h.fs, h.path, h.cwd, isCi);
  if (!answer || !canLoadLaterPart()) {
    return null;
  }
  laterPart().attachConfirmation(h);
  return h.isForThisProject(answer, isCi) ? answer : null;
}
