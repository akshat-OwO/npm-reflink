use super::*;

#[test]
fn hook_resolution_wrappers_match_npm() {
    const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {
  wrapHostedGitFromUrl,
  wrapSemverSatisfies,
  cachePicks,
  saveLockfileText,
} = require(process.argv[1]);
const npmDir = process.argv[2];
const dirOf = (name, base) =>
  path.dirname(require.resolve(`${name}/package.json`, { paths: [base] }));
const npaDir = dirOf('npm-package-arg', npmDir);
const pickDir = dirOf('npm-pick-manifest', dirOf('pacote', npmDir));
const hosted = require(require.resolve('hosted-git-info', { paths: [npaDir] }));
const semver = require(require.resolve('semver', { paths: [pickDir] }));
const pick = require(require.resolve('npm-pick-manifest', { paths: [dirOf('pacote', npmDir)] }));

// A seeded generator, so a failure reproduces. `Math.imul` keeps the product exact, and the high
// bits pick the value, since an LCG's low bits cycle quickly.
let seed = 165;
const rand = (n) => {
  seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff;
  return Math.floor((seed * n) / 2147483648);
};
const attempt = (fn) => {
  try {
    return { value: fn() };
  } catch (err) {
    return { error: { name: err.name, message: err.message, code: err.code } };
  }
};
const sameOutcome = (a, b, what) => {
  assert.deepEqual(b.error, a.error, what);
  if (!a.error) {
    assert.deepEqual(b.value && { ...b.value }, a.value && { ...a.value }, what);
  }
};

// `fromUrl`: registry specs, Git URLs and shorthands, paths, and random strings.
const fromUrl = wrapHostedGitFromUrl(hosted.fromUrl);
const specs = [
  '^4.17.21', '1.2.3', 'v1.2.3', '~1.2', '>=1 <2', '1.x || >=2.5.0', '*', '', 'latest', 'next',
  'user/repo', 'user/repo#semver:^1.0.0', 'user/repo#v1', 'github:user/repo', 'gitlab:a/b#c',
  'bitbucket:a/b', 'gist:abc', 'git@github.com:a/b.git', 'git+ssh://git@github.com/a/b.git',
  'git+https://github.com/a/b.git', 'https://github.com/a/b', 'git://gitlab.com/a/b.git#v1',
  'a@b', 'user@host:a/b', 'npm:foo@^1', 'file:../a', './a', '../a', '/abs', 'C:\\a', 'a b',
  '#x', 'x#y', '@scope/pkg', 'foo@1', 'é', '\t1.0.0\n', 'www.github.com/a/b',
];
const fixed = specs.length;
const alphabet = 'abcXYZ0129 .-_^~<>=|*#!$%&\'()+,;?[]\\{}\t\né:/@';
for (let i = 0; i < 2000; i++) {
  let s = '';
  for (let n = rand(24); n > 0; n--) {
    // Mostly without `:`, `/` or `@`, which the wrapper answers without `fromUrl`.
    s += alphabet[rand(i % 4 === 0 ? alphabet.length : alphabet.length - 3)];
  }
  specs.push(s);
}
const cyclic = {};
cyclic.self = cyclic;
// Options `fromUrl` can't key its cache by throw, here as in `fromUrl` (slowly: only the fixed specs).
specs.forEach((spec, i) => {
  for (const opts of [undefined, { noGitPlus: true, noCommittish: true }, {}, ...(i < fixed ? [cyclic] : [])]) {
    const a = attempt(() => hosted.fromUrl(spec, opts));
    for (let i = 0; i < 2; i++) {
      sameOutcome(a, attempt(() => fromUrl.call(hosted, spec, opts)), `fromUrl ${JSON.stringify(spec)}`);
    }
  }
});
assert.equal(fromUrl.call(hosted, 'user/repo').user, 'user');
assert.equal(fromUrl.call(hosted, 'github:user/repo').project, 'repo');

// `satisfies`: versions, ranges and every kind of options semver tells apart.
const satisfies = wrapSemverSatisfies(semver.satisfies, semver.Range);
const versions = [
  '1.2.3', '1.2.3-beta.1', 'v1.2.3', '=1.2.3', ' 1.2.3 ', '01.2.3', '1.2', 'x', '', null, undefined,
  '2.0.0', '0.0.1', new semver.SemVer('1.2.3'), new semver.SemVer('1.2.3-a', { loose: true }), 7,
];
const ranges = [
  '^1', '>=1.2.3-0', '*', '', '~1.2', 'blah', '1.x || 2.x', '  ^1  ', '>1.2.3 <2', '1.2.3 - 2',
  '=1.2.3', 'v1', '^0.0.1', '<=1.2.3-beta.2', null, undefined, 3,
  new semver.Range('^1'), new semver.Range('^1', { includePrerelease: true }),
  new semver.Comparator('>=1.2.0'),
];
const tokens = ['^', '~', '>=', '<', '1', '2.3', '.x', '*', ' || ', ' ', ' - ', '1.2.3-beta.1', 'v', '=', 'a'];
for (let i = 0; i < 400; i++) {
  let r = '';
  for (let n = 1 + rand(5); n > 0; n--) {
    r += tokens[rand(tokens.length)];
  }
  ranges.push(r);
}
const semverOptions = [
  undefined, null, false, true, 1, 'x', {}, { loose: true }, { includePrerelease: true },
  { loose: 1, includePrerelease: 'yes' }, { loose: false, includePrerelease: 0 },
];
for (const v of versions) {
  for (const r of ranges) {
    for (const o of semverOptions) {
      const a = attempt(() => semver.satisfies(v, r, o));
      for (let i = 0; i < 2; i++) {
        assert.deepEqual(
          attempt(() => satisfies(v, r, o)),
          a,
          `satisfies(${String(v)}, ${String(r)}, ${JSON.stringify(o)})`,
        );
      }
    }
  }
}

// `npm-pick-manifest`: tags, versions and ranges against packuments with valid, unparseable and
// missing publish times, staged and restricted versions, and every option it reads. `reached`
// counts the picks that reach npm's function.
const packument = (variant) => {
  const v = (version, extra = {}) => ({ name: 'p', version, ...extra });
  const pk = {
    name: 'p',
    'dist-tags': { latest: '1.2.0', next: '2.0.0-rc.1', old: '0.9.0', gone: '9.9.9' },
    versions: {
      '0.9.0': v('0.9.0'),
      '1.0.0': v('1.0.0', { bin: './cli.js' }),
      '1.1.0': v('1.1.0', { deprecated: 'use 1.2' }),
      '1.2.0': v('1.2.0', { engines: { node: '>=999' } }),
      '1.3.0': v('1.3.0'),
      '2.0.0-rc.1': v('2.0.0-rc.1'),
      '2.0.0': v('2.0.0', { bin: ['a/b.js'] }),
    },
    time: {
      created: '2019-01-01T00:00:00.000Z',
      modified: '2023-01-01T00:00:00.000Z',
      '0.9.0': '2019-06-01T00:00:00.000Z',
      '1.0.0': '2020-01-01T00:00:00.000Z',
      '1.1.0': '2020-06-01T00:00:00.000Z',
      '1.2.0': '2021-01-01T00:00:00.000Z',
      '1.3.0': '2021-06-01T00:00:00.000Z',
      '2.0.0-rc.1': '2022-01-01T00:00:00.000Z',
      '2.0.0': '2022-06-01T00:00:00.000Z',
    },
    stagedVersions: { versions: { '3.0.0': v('3.0.0') } },
    policyRestrictions: { message: 'blocked', versions: { '1.0.1': v('1.0.1') } },
  };
  if (variant === 'unparseable') {
    pk.time['1.3.0'] = 'not a date';
  } else if (variant === 'untimed') {
    delete pk.time;
  } else if (variant === 'inherited') {
    // `time` has no `constructor` entry, so `isBefore` reads `Object.prototype.constructor`.
    pk.versions.constructor = v('constructor');
    pk['dist-tags'].odd = 'toString';
  } else if (variant === 'partial') {
    delete pk.time['1.1.0'];
    pk.time['1.2.0'] = '';
  }
  return pk;
};
const wanteds = [
  '^1', '1.1.0', '1.3.0', 'latest', 'next', 'old', 'gone', 'odd', '*', '', undefined, null, 'constructor',
  '>=2.0.0-0', '<=1.1.0', '^3', 'nope', 'npm:x@1', '1.x || 2', '^1.0.1', 'v1.0.0',
];
const pickOptions = [
  {}, { before: '2021-03-01' }, { before: new Date('2020-03-01') }, { before: Date.parse('2022-03-01') },
  { before: 'garbage' }, { before: null }, { defaultTag: 'next' }, { defaultTag: 'gone' },
  { includeStaged: true }, { nodeVersion: 'v1000.0.0' }, { npmVersion: '99.0.0' },
  { avoid: '1.2.0' }, { avoid: '^1', avoidStrict: true }, { avoid: '>=0', avoidStrict: true },
  // After `includeStaged: true` picked `3.0.0` for `^3`, which only a staged version satisfies.
  { includeStaged: 0 },
];
for (const variant of ['timed', 'unparseable', 'untimed', 'inherited', 'partial']) {
  const pk = packument(variant);
  let reached = 0;
  const wrapped = cachePicks((p, w, o) => {
    reached += 1;
    return pick(p, w, o);
  });
  for (const wanted of wanteds) {
    for (const opts of pickOptions) {
      const what = `${variant} ${String(wanted)} ${JSON.stringify(opts)}`;
      const a = attempt(() => pick(pk, wanted, opts));
      const b = attempt(() => wrapped(pk, wanted, opts));
      reached = 0;
      const c = attempt(() => wrapped(pk, wanted, opts));
      for (const got of [b, c]) {
        assert.deepEqual(got.error, a.error, what);
        if (!a.error && !opts.avoid) {
          // npm returns the packument's own manifest, normalized in place, and so does the cache.
          assert.equal(got.value, a.value, what);
        } else if (!a.error) {
          assert.deepEqual(got.value, a.value, what);
        }
      }
      // A pick that returned is reused, unless `avoid` makes npm return a copy.
      assert.equal(reached, a.error || opts.avoid ? 1 : 0, what);
    }
  }
}

// `saveLockfileText` hands `Shrinkwrap#save` the text, and leaves the rest of `save` to it.
(async () => {
  const arboristLib = path.join(dirOf('@npmcli/arborist', npmDir), 'lib');
  const Shrinkwrap = require(path.join(arboristLib, 'shrinkwrap.js'));
  const project = () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'npm-reflink-lock-'));
    fs.writeFileSync(path.join(dir, 'package.json'), '{"name":"p","version":"1.0.0"}\n');
    return dir;
  };
  const lockOf = (dir) => fs.readFileSync(path.join(dir, 'package-lock.json'), 'utf8');
  const options = { format: '  ' };

  const plain = project();
  const plainMeta = await Shrinkwrap.load({ path: plain });
  await plainMeta.save(options);

  const reused = project();
  const meta = await Shrinkwrap.load({ path: reused });
  await saveLockfileText(meta, options, meta.toString(options));
  assert.equal(lockOf(reused), lockOf(plain).replaceAll(plain, reused));
  assert.equal(
    fs.statSync(path.join(reused, 'package-lock.json')).mode,
    fs.statSync(path.join(plain, 'package-lock.json')).mode,
  );
  assert.equal(Object.hasOwn(meta, 'toString'), false);

  await saveLockfileText(meta, options, 'given text');
  assert.equal(lockOf(reused), 'given text', 'save wrote the text it was given');
  assert.equal(Object.hasOwn(meta, 'toString'), false);
  await saveLockfileText(meta, options, null);
  assert.equal(lockOf(reused), lockOf(plain).replaceAll(plain, reused), 'no text: save serializes');
  for (const dir of [plain, reused]) {
    fs.rmSync(dir, { recursive: true, force: true });
  }
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

    if !assert_npm_available() {
        return;
    }
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        assert!(
            !require_npm_parity(),
            "could not resolve the active npm directory"
        );
        return;
    };
    let hook = hook_bundle_path();
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(hook)
        .arg(&npm_dir)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "resolution wrapper test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        stderr_str(&out),
    );
}
