function reifyIgnoresLinkedActualChildren(text) {
  if (typeof text !== 'string') {
    return false;
  }
  const code = stripJsComments(text.includes('\r\n') ? text.replace(/\r\n/g, '\n') : text);
  if (code === null) {
    return false;
  }
  const reify = reifyMethodSpan(code, '\n  async reify (options = {}) {\n');
  const diffTrees = reifyMethodSpan(code, '\n  [_diffTrees] () {\n');
  const builder = reifyMethodSpan(
    code,
    '\n  #buildLinkedActualForDiff (idealTree, actualTree) {\n',
  );
  if (!reify || !diffTrees || !builder) {
    return false;
  }
  const spans = [reify, diffTrees, builder].sort((a, b) => a.start - b.start);
  if (spans[0].end > spans[1].start || spans[1].end > spans[2].start) {
    return false;
  }
  let outside = code.slice(0, spans[0].start);
  for (let k = 0; k < spans.length; k += 1) {
    outside += code.slice(spans[k].end, k + 1 < spans.length ? spans[k + 1].start : code.length);
  }
  if (
    /\bactualTree\b/.test(outside) ||
    !outsideKeepsLinkedLifecycle(outside) ||
    !diffTreesCallersAudited(code, { reify, diffTrees, builder })
  ) {
    return false;
  }
  return (
    reifyBodyReadsOnlyRoot(reify.body) &&
    diffTreesReadsOnlyRoot(diffTrees.body) &&
    builderReadsOnlyRoot(builder.body)
  );
}

function reifyDetachesInert(text) {
  if (typeof text !== 'string') {
    return false;
  }
  const code = text.includes('\r\n') ? text.replace(/\r\n/g, '\n') : text;
  return new RegExp(
    String.raw`\n {4}await this\[_saveIdealTree\]\(options\)\n(?: {4}\/\/ ` +
    String.raw`clean inert\n)? {4}for \(const node of ` +
    String.raw`this\.idealTree\.inventory\.values\(\)\) \{\n {6}if ` +
    String.raw`\(node\.inert\) \{\n {8}node\.parent = null\n {6}\}\n ` +
    String.raw`{4}\}\n`,
  ).test(code);
}

function reifyTrashesSkippedOptional(text) {
  if (typeof text !== 'string') {
    return false;
  }
  const code = text.includes('\r\n') ? text.replace(/\r\n/g, '\n') : text;
  return (
    new RegExp(
      String.raw`\n {6}if \(node\.optional\) \{\n ` +
      String.raw`{8}checkEngine\(node\.package, npmVersion, nodeVersion, ` +
      String.raw`false\)\n {8}checkPlatform\(node\.package, false, \{ cpu, ` +
      String.raw`os, libc \}\)\n {6}\}\n`,
    ).test(code) &&
    new RegExp(
      String.raw`\n {4}await this\[_saveIdealTree\]\(options\)\n(?: ` +
      String.raw`{4}this\.#linkedActualForDiff = null\n)? {4}\/\/ clean up ` +
      String.raw`any trash that is still in the tree\n {4}for \(const path ` +
      String.raw`of this\[_trashList\]\) \{\n`,
    ).test(code) &&
    /\n {6}const set = optionalSet\(node\)\n {6}for \(node of set\) \{\n/.test(code)
  );
}

function postResolveDetachSkipped(tree, { reifySource, arboristLib, options, path }) {
  if (reifyDetachesInert(reifySource)) {
    for (const node of tree.inventory.values()) {
      if (node.inert) {
        node.parent = null;
      }
    }
    return;
  }
  if (!reifyTrashesSkippedOptional(reifySource)) {
    return;
  }
  const optionalSet = require(path.join(arboristLib, 'optional-set.js'));
  const { checkEngine, checkPlatform } = require(
    require.resolve('npm-install-checks', { paths: [path.join(arboristLib, 'arborist')] }),
  );
  const { npmVersion, nodeVersion, cpu, os, libc } = options;
  const trash = new Set();
  for (const node of tree.inventory.values()) {
    if (!node.optional || node.isProjectRoot) {
      continue;
    }
    try {
      checkEngine(node.package, npmVersion, nodeVersion, false);
      checkPlatform(node.package, false, { cpu, os, libc });
    } catch {
      for (const member of optionalSet(node)) {
        trash.add(member);
      }
    }
  }
  for (const node of trash) {
    if (node.root === tree) {
      node.parent = null;
    }
  }
}

const REIFY_LINKED_DEFINITION = new RegExp(
  String.raw`\n {4}const linked = (?:!this\.options\.global &&\s+)?` +
    String.raw`\(options\.installStrategy \|\| this\.options\.installStrategy\) === 'linked'\n`,
);

const REIFY_LINKED_BUILD_CALL = new RegExp(
  String.raw`\n {4}if \(linked\) \{\n\n*` +
    String.raw`(?: {6}log\.warn\('reify', 'The "linked" install strategy` +
      String.raw` is EXPERIMENTAL and may contain bugs\.'\)\n)?` +
    String.raw` {6}this\.idealTree = await this\.createIsolatedTree\(\)\n` +
    String.raw`(?: {6}isolatedTree = this\.idealTree\n)?` +
    String.raw` {6}if \(this\.actualTree\) \{\n` +
    String.raw` {8}this\.#linkedActualForDiff = this\.#buildLinkedActualForDiff\(\n` +
    String.raw` {10}this\.idealTree, this\.actualTree\n {8}\)\n {6}\}\n\n*` +
    String.raw`(?: {6}this\.#linkedIdealForAudit = oldTree\n)?` +
    String.raw` {4}\}\n(?: {4}try \{\n {6}| {4})await this\[_diffTrees\]\(\)\n` +
    String.raw` {4,6}await this(?:\.#reifyPackages|\[_reifyPackages\])\(\)\n`,
  'g',
);

const REIFY_LINKED_FIELD = '\n  #linkedActualForDiff = null\n';

function outsideKeepsLinkedLifecycle(outside) {
  const at = outside.indexOf(REIFY_LINKED_FIELD);
  if (at === -1 || outside.indexOf(REIFY_LINKED_FIELD, at + 1) !== -1) {
    return false;
  }
  const rest = outside.slice(0, at) + outside.slice(at + REIFY_LINKED_FIELD.length - 1);
  return !/#linkedActualForDiff\b/.test(rest);
}

const REIFY_PACKAGES_HEADERS = [
  '\n  async #reifyPackages () {\n',
  '\n  async [_reifyPackages] () {\n',
];
const REIFY_BUNDLES_RELOAD_HEADER =
  '\n  [_loadBundlesAndUpdateTrees] (depth = 0, bundlesByDepth) {\n';
const REIFY_SHRINKWRAPS_RELOAD_HEADER = '\n  [_loadShrinkwrapsAndUpdateTrees] () {\n';

function withinSpan(span, at) {
  return span !== null && at > span.start && at < span.end;
}

function auditReifySymbolUses(code, name, allowed, { private: isPrivate = false } = {}) {
  let declarations = 0;
  const blanked = code.replace(
    new RegExp(String.raw`\nconst _${name} = Symbol(?:\.for)?\((['"])${name}\1\)\n`, 'g'),
    (decl) => {
      declarations += 1;
      return decl.replace(/[^\n]/g, ' ');
    },
  );
  if (new RegExp(String.raw`(['"\x60])${name}\1`).test(blanked)) {
    return -1;
  }
  const uses = isPrivate
    ? new RegExp(String.raw`#${name}\b|\b_${name}\b`, 'g')
    : new RegExp(String.raw`\b_${name}\b`, 'g');
  for (const m of blanked.matchAll(uses)) {
    if (!allowed(m.index)) {
      return -1;
    }
  }
  return declarations;
}

function diffTreesCallersAudited(code, { reify, diffTrees, builder }) {
  const packagesHeaders = REIFY_PACKAGES_HEADERS.filter((h) => code.includes(h));
  if (packagesHeaders.length !== 1) {
    return false;
  }
  const packagesHeader = packagesHeaders[0];
  const packages = reifyMethodSpan(code, packagesHeader);
  const bundles = reifyMethodSpan(code, REIFY_BUNDLES_RELOAD_HEADER);
  const hasShrinkwraps = /loadShrinkwrapsAndUpdateTrees/.test(code);
  const shrinkwraps = hasShrinkwraps
    ? reifyMethodSpan(code, REIFY_SHRINKWRAPS_RELOAD_HEADER)
    : null;
  if (!packages || !bundles || (hasShrinkwraps && !shrinkwraps)) {
    return false;
  }
  const spans = [reify, diffTrees, builder, packages, bundles, shrinkwraps]
    .filter(Boolean)
    .sort((a, b) => a.start - b.start);
  for (let k = 1; k < spans.length; k += 1) {
    if (spans[k - 1].end > spans[k].start) {
      return false;
    }
  }
  const reloads = [bundles, shrinkwraps];
  const diffUses = auditReifySymbolUses(
    code,
    'diffTrees',
    (at) =>
      at === diffTrees.start + '\n  ['.length ||
      withinSpan(reify, at) ||
      (code.slice(at - 'this['.length, at + '_diffTrees]()'.length) === 'this[_diffTrees]()' &&
        reloads.some((span) => withinSpan(span, at))),
  );
  const reloadAllowed = (span, name) => (at) =>
    withinSpan(span, at) ||
    (withinSpan(packages, at) &&
      code.slice(at - '\n        '.length, at + name.length + ',\n'.length) ===
        `\n        ${name},\n`);
  const bundleUses = auditReifySymbolUses(
    code,
    'loadBundlesAndUpdateTrees',
    reloadAllowed(bundles, '_loadBundlesAndUpdateTrees'),
  );
  const shrinkwrapUses = auditReifySymbolUses(
    code,
    'loadShrinkwrapsAndUpdateTrees',
    reloadAllowed(shrinkwraps, '_loadShrinkwrapsAndUpdateTrees'),
  );
  const packagesNameAt = packages.start + packagesHeader.indexOf('ifyPackages') - '_re'.length;
  const packagesUses = auditReifySymbolUses(
    code,
    'reifyPackages',
    (at) => at === packagesNameAt || withinSpan(reify, at),
    { private: true },
  );
  const reifyCalls = [...reify.body.matchAll(/#reifyPackages\b|\b_reifyPackages\b/g)].length;
  return (
    diffUses === 1 &&
    bundleUses === 1 &&
    shrinkwrapUses === (hasShrinkwraps ? 1 : 0) &&
    packagesUses === (packagesHeader.includes('[_reifyPackages]') ? 1 : 0) &&
    reifyCalls === 1
  );
}

const DIFF_TREES_INCLUDE_ROOT_DEPS = [
  '',
  '    const includeWorkspaces = this.options.workspacesEnabled',
  '    const includeRootDeps = !includeWorkspaces',
  '      || this.options.includeWorkspaceRoot && this.options.workspaces.length > 0',
  '',
].join('\n');

function reifyBodyReadsOnlyRoot(body) {
  if (!REIFY_LINKED_DEFINITION.test(body)) {
    return false;
  }
  const assign = '\n    this.actualTree = this.idealTree\n';
  const at = body.indexOf(assign);
  if (at === -1 || body.indexOf(assign, at + 1) !== -1) {
    return false;
  }
  let before = body.slice(0, at);
  const after = body.slice(at + assign.length);

  const builds = [...before.matchAll(REIFY_LINKED_BUILD_CALL)];
  const diffCalls = [...body.matchAll(/\b_diffTrees\b/g)];
  if (builds.length !== 1 || diffCalls.length !== 1) {
    return false;
  }
  const buildEnd = builds[0].index + builds[0][0].length;
  if (diffCalls[0].index < builds[0].index || diffCalls[0].index >= buildEnd) {
    return false;
  }
  const resets = [...body.matchAll(/\n {4,6}this\.#linkedActualForDiff = null\n/g)];
  const uses = [...body.matchAll(/#linkedActualForDiff\b/g)];
  if (resets.length !== 1 || resets[0].index < buildEnd - 1 || uses.length !== 2) {
    return false;
  }
  before = before.slice(0, builds[0].index) + before.slice(buildEnd);

  const reconcile = reifyStatementBlock(
    before,
    /\n {4}if \(this\.diff && this\.diff\.filterSet\.size && !linked\) \{\n/,
  );
  if (reconcile) {
    let block = reconcile.block;
    block = dropAll(block, /\bthis\.actualTree\.inventory\.get\(loc\)/g).rest;
    block = dropAll(block, /\bthis\.actualTree\.inventory\.entries\(\)/g).rest;
    if (/\bactualTree\b/.test(block)) {
      return false;
    }
    before = before.slice(0, reconcile.start) + before.slice(reconcile.end);
  }
  if (/\bactualTree\b/.test(before)) {
    return false;
  }

  let rest = after;
  rest = dropAll(rest, /\bthis\.actualTree\.meta\.save\(\)/g).rest;
  rest = dropAll(rest, /\bthis\.actualTree\.target\b/g).rest;
  rest = dropAll(rest, /\btreeCheck\(this\.actualTree\)/g).rest;
  return !/\bactualTree\b/.test(rest);
}

function diffTreesReadsOnlyRoot(body) {
  const wrapperUses = [...body.matchAll(/#linkedActualForDiff\b/g)].length;
  let rest = body;
  const global = reifyStatementBlock(
    rest,
    /\n {4}if \(this\.options\.global && this\.explicitRequests\.size\) \{\n/,
    '\n    } else {\n',
  );
  if (global) {
    let block = global.block;
    block = dropAll(block, /\bconst actualTree = this\.actualTree\.target\n/g).rest;
    block = dropAll(block, /\bactualTree\.children\.get\(name\)/g).rest;
    if (/\bactualTree\b/.test(block)) {
      return false;
    }
    rest = rest.slice(0, global.start) + rest.slice(global.end);
  }
  const fallback = dropAll(rest, /\bactual: this\.#linkedActualForDiff \|\| this\.actualTree,/g);
  if (fallback.count !== 1) {
    return false;
  }
  const guard = dropAll(
    fallback.rest,
    new RegExp(
      String.raw`\bif \(!this\.#linkedActualForDiff\) \{\n\s*const actual = ` +
      String.raw`this\.actualTree\.children\.get\(ws\)\n`,
      'g',
    ),
  );
  const trees = dropAll(
    guard.rest,
    new RegExp(
      String.raw`\bconst trees = this\.#linkedActualForDiff \? ` +
      String.raw`\[this\.idealTree\] : \[this\.idealTree, ` +
      String.raw`this\.actualTree\]\n`,
      'g',
    ),
  );
  if (wrapperUses !== fallback.count + guard.count + trees.count) {
    return false;
  }
  rest = trees.rest;
  if (body.includes(DIFF_TREES_INCLUDE_ROOT_DEPS)) {
    rest = dropAll(
      rest,
      new RegExp(
        String.raw`\n {6}if \(includeRootDeps\) \{\n\s*for \(const tree of ` +
        String.raw`\[this\.idealTree, this\.actualTree\]\) \{\n`,
        'g',
      ),
    ).rest;
  }
  return !/\bactualTree\b/.test(rest) && !/#linkedActualForDiff\b/.test(rest);
}

function builderReadsOnlyRoot(body) {
  if (
    /#linkedActualForDiff\b/.test(body) ||
    [...body.matchAll(/\breturn\b/g)].length !== 1 ||
    !body.endsWith('\n    return wrapper')
  ) {
    return false;
  }
  for (const m of body.matchAll(/\bwrapper\s*=(?!=)/g)) {
    const value = body.slice(m.index + m[0].length);
    if (!/^ new Isolated(?:Link|Node)\(actualTree\)\n/.test(value)) {
      return false;
    }
  }
  if (
    !body.includes('const combined = new Map()') ||
    !body.includes('for (const child of idealTree.children.values())') ||
    !body.includes('wrapper.children = combined') ||
    !body.includes('wrapper.fsChildren = new Set()')
  ) {
    return false;
  }
  const rest = body
    .replace(/\bactualTree\.children\.get\.bind\(actualTree\.children\)/g, '')
    .replace(/\bnew Isolated(?:Link|Node)\(actualTree\)/g, '')
    .replace(
      /\bactualTree\.(?:isLink|binPaths|edgesOut|integrity|inventory)\b(?!\s*(?:\??\.|\[|\())/g,
      '',
    );
  return rest !== body && !/\bactualTree\b/.test(rest);
}

function canSkipLinkedLoadActual(arb, options = {}) {
  if (!arb || typeof arb !== 'object') {
    return false;
  }
  const base = arb.options && typeof arb.options === 'object' ? arb.options : {};
  const call = options && typeof options === 'object' ? options : {};
  if (base.global || call.global) {
    return false;
  }
  const strategy = call.installStrategy || base.installStrategy;
  if (strategy !== 'linked') {
    return false;
  }
  if (base.packageLockOnly || call.packageLockOnly) {
    return false;
  }
  if (
    base.workspacesEnabled === false ||
    call.workspacesEnabled === false ||
    (Array.isArray(base.workspaces) && base.workspaces.length > 0) ||
    (Array.isArray(call.workspaces) && call.workspaces.length > 0)
  ) {
    return false;
  }
  if (arb.actualTree) {
    return false;
  }
  return typeof arb.path === 'string' && arb.path.length > 0;
}
