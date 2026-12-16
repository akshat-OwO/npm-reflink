function packageBinTargets(manifest) {
  if (!manifest || !manifest.bin) {
    return [];
  }
  const bin =
    typeof manifest.bin === 'string' ? { [manifest.name]: manifest.bin } : manifest.bin;
  return Object.values(bin).filter((target) => typeof target === 'string');
}

function pickSha512(integrity) {
  if (!integrity) {
    return null;
  }
  const digests = new Set(
    String(integrity)
      .trim()
      .split(/\s+/)
      .map((token) => token.split('?')[0])
      .filter((token) => token.startsWith('sha512-')),
  );
  if (digests.size !== 1) {
    return null;
  }
  const [digest] = digests;
  return /^sha512-[A-Za-z0-9+/]{86}==$/.test(digest) ? digest : null;
}

function sha1OnlyIntegrity(integrity) {
  if (typeof integrity !== 'string') {
    return null;
  }
  const tokens = integrity
    .trim()
    .split(/\s+/)
    .filter(Boolean)
    .map((token) => token.split('?')[0]);
  const digests = new Set(tokens);
  if (tokens.length === 0 || digests.size !== 1) {
    return null;
  }
  const [digest] = digests;
  return /^sha1-[A-Za-z0-9+/]{27}=$/.test(digest) ? digest : null;
}

function mayRunBuildScripts(node) {
  if (
    !node ||
    node.isLink ||
    node.isProjectRoot ||
    node.isRoot ||
    node.isWorkspace ||
    node.inBundle ||
    node.patched ||
    typeof node.path !== 'string' ||
    typeof node.location !== 'string'
  ) {
    return false;
  }
  const scripts = node.package && node.package.scripts;
  return Boolean(
    node.hasInstallScript || (scripts && BUILD_SCRIPT_EVENTS.some((event) => scripts[event])),
  );
}

function linuxLibc() {
  if (process.platform !== 'linux') {
    return null;
  }
  try {
    const report = process.report;
    const excludeNetwork = report.excludeNetwork;
    report.excludeNetwork = true;
    const header = report.getReport().header;
    report.excludeNetwork = excludeNetwork;
    return header.glibcVersionRuntime ? `glibc ${header.glibcVersionRuntime}` : 'musl';
  } catch {
    return 'unknown';
  }
}
