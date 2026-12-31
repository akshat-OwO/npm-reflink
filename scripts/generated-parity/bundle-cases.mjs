// Replays for #399. Every difference goes through the normal comparator.
const version = '1.0.0';
const project = { name: 'project', version };
const install = (...edits) => ({ edits, run: ['install'] });
const lock = (location, key, value) => ({
  file: 'package-lock.json', key: ['packages', location, ...key], value,
});

const reinstall = { edits: [{ remove: 'node_modules' }], run: ['ci'] };
const relock = {
  edits: [{ remove: 'node_modules' }, { remove: 'package-lock.json' }], run: ['install', '--no-audit'],
};
const everyInstall = [
  { edits: [], run: ['ci'] },
  reinstall,
  install(),
  { ...reinstall, run: ['install'] },
  relock,
  install(),
  reinstall,
];

const omitted = ['inner', 'leaf'].map((name) => lock(`node_modules/host/node_modules/${name}`, [], null));

// Replays for #484, one for each unusual bundle.
const shapes = {
  'bundle-directories-bin': {
    packages: {
      host: { [version]: {
        dependencies: { tool: version }, bundleDependencies: ['tool'], $bundled: { tool: version },
      } },
      tool: { [version]: { directories: { bin: './bin' }, $files: ['bin/tool-one', 'bin/tool-two'] } },
    },
    root: { dependencies: { host: version } },
  },
  'bundle-overrides': {
    packages: {
      host: { [version]: {
        dependencies: { inner: version }, bundleDependencies: ['inner'], $bundled: { inner: version, leaf: version },
      } },
      inner: { [version]: { dependencies: { leaf: '^1.0.0' } } },
      user: { [version]: { dependencies: { leaf: '^1.0.0' } } },
      leaf: { [version]: {}, '2.0.0': {} },
    },
    root: { dependencies: { host: version, user: version }, overrides: { leaf: '2.0.0' } },
    steps: ['ci', 'install'].map((command) => ({ edits: [...omitted, ...reinstall.edits], run: [command] })),
  },
  'bundle-replaces-locked': {
    packages: {
      host: { [version]: {
        dependencies: { inner: version, leaf: '^1.0.0' }, bundleDependencies: ['inner'],
        $bundled: { inner: version, leaf: version }, $markBundled: true,
      } },
      inner: { [version]: { dependencies: { leaf: '^1.0.0' } } },
      leaf: { [version]: { bin: 'leaf.js' }, '1.1.0': { bin: 'leaf.js' }, '2.0.0': {} },
    },
    root: { dependencies: { host: version, leaf: '2.0.0' } },
  },
  'bundle-lacks-listed': {
    packages: {
      host: { [version]: {
        dependencies: { inner: version, peer: '^1.0.0', deep: '2.0.0' },
        bundleDependencies: ['inner'], $bundled: { inner: version },
      } },
      inner: { [version]: { peerDependencies: { peer: '>=1' } } },
      peer: { [version]: { bin: 'peer.js', dependencies: { deep: '^1.0.0' } }, '2.0.0': {} },
      deep: { [version]: {}, '2.0.0': {} },
    },
    root: { dependencies: { host: version, peer: '2.0.0' } },
  },
  'bundle-install-fields': {
    packages: {
      host: { [version]: {
        dependencies: { inner: version }, bundleDependencies: ['inner'], $bundled: { inner: version },
      } },
      inner: { [version]: {
        _resolved: 'https://registry.example/inner.tgz', _integrity: 'sha512-AAAA', _hasShrinkwrap: true,
        _requiredBy: ['/host'], bundleDependencies: false, deprecated: false,
      } },
    },
    root: { dependencies: { host: version } },
  },
};

export function bundleCase(seed) {
  if (Object.hasOwn(shapes, seed)) {
    const { packages, root, steps = [] } = shapes[seed];
    return {
      seed, npmrc: {}, packages, files: { 'package.json': { ...project, ...root } }, steps: [...everyInstall, ...steps],
    };
  }
  const packages = {
    'zeta-js': { '1.2.3': {} },
    lam: { [version]: {
      dependencies: { 'zeta-js': '1.2.3' }, bundleDependencies: ['zeta-js'], $bundled: { 'zeta-js': '1.2.3' },
    } },
    beta: { [version]: { dependencies: { lam: version }, os: ['npm-reflink-nowhere'] } },
  };
  if (seed === 'bundle-workspace') {
    return {
      seed, npmrc: {}, npm: [11, 12],
      packages: { ...packages, chi: { [version]: {} } },
      files: {
        'package.json': { ...project, workspaces: ['packages/*'] },
        'packages/w/package.json': { name: 'zeta-js', version: '1.2.3', dependencies: { chi: version } },
      },
      steps: [
        install({ file: 'package.json', key: ['optionalDependencies', 'beta'], value: version }),
        install(),
      ],
    };
  }
  if (seed === 'bundle-dev-optional') {
    const root = { ...project, optionalDependencies: { beta: version }, devDependencies: { 'zeta-js': '1.2.3' } };
    return {
      seed, npmrc: {}, npm: [10, 11], versions: ['10.9.11', '11.6.1'], packages,
      files: { 'package.json': { ...root, dependencies: { 'zeta-js': '1.2' } } },
      steps: [{ run: ['ci'], edits: [
        { file: 'package.json', key: ['dependencies', 'zeta-js'], value: null },
        lock('node_modules/lam/node_modules/zeta-js', [], null),
        lock('', [], root),
        lock('node_modules/zeta-js', ['optional'], true),
      ] }],
    };
  }
  if (seed === 'bundle-peer') {
    const bundle = { dependencies: { i: '*' }, bundleDependencies: ['i'], $bundled: { i: version } };
    return {
      seed, npmrc: {}, npm: [10],
      packages: {
        a: { [version]: { optionalDependencies: { k: '*' } } },
        h: { [version]: bundle }, k: { [version]: bundle },
        i: { [version]: { peerDependencies: { h: '*' } } },
      },
      files: { 'package.json': { ...project, dependencies: { a: version, h: version } } },
      steps: [{ run: ['ci'], edits: [
        { file: 'package.json', key: ['dependencies', 'h'], value: null },
        lock('', ['dependencies', 'h'], null),
        lock('node_modules/h', ['optional'], true),
        lock('node_modules/h', ['peer'], true),
      ] }],
    };
  }
  if (seed === 'bundle-skipped-child') {
    return {
      seed, npmrc: {}, npm: [12],
      packages: {
        alpha: { '1.1.0': {
          dependencies: { beta: '~1.1.0' }, bundleDependencies: ['beta'],
          $bundled: { beta: '1.1.0', '@one/kappa': '1.1.0', delta: version, '@one/alpha': '1.2.3' },
        } },
        beta: { '1.1.0': { dependencies: { '@one/kappa': '1.1.0', delta: '^1.0.0' } } },
        '@one/alpha': {
          '1.1.0': { os: ['win32'], dependencies: { nu: version } },
          '1.2.3': { peerDependencies: { alpha: '>=0.3.0' } },
        },
        nu: { [version]: { dependencies: { '@one/kappa': '2.x' } }, '2.0.0': {} },
        delta: { [version]: { dependencies: { alpha: '*' } }, '1.1.0': {} },
        '@one/kappa': { '1.1.0': { optionalDependencies: { '@one/alpha': '~1.1.0' } }, '2.1.0': {} },
      },
      files: { 'package.json': { ...project, devDependencies: { alpha: '1.1.0', nu: '2.0.0' } } },
      steps: [
        install(),
        install({ file: 'package.json', key: ['dependencies', 'delta'], value: '~1.1.0' }),
        install(),
      ],
    };
  }
  return null;
}
