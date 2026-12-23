import { generateCase } from '../generated-parity/generate.mjs';
const [kind, count, base] = process.argv.slice(2);
const deps = (p) => Object.keys({ ...p.dependencies, ...p.optionalDependencies, ...p.peerDependencies });
const listed = (p) => (p.bundleDependencies === true ? Object.keys(p.dependencies || {}) : p.bundleDependencies || []);
const wanted = {
  again: (c, bundlers) => bundlers.some(({ name, p }) => {
    const inside = Object.entries(p.$bundled).map(([n, v]) => c.packages[n]?.[v]).filter(Boolean);
    return inside.some((q) => deps(q).includes(name)) && inside.some((q) => listed(q).length > 0);
  }),
  flags: (c, bundlers) => bundlers.length > 0 && c.steps.filter((s) => s.run[0] === 'install' && s.edits.length > 0).length > 1
    && Object.values(c.packages).flatMap((v) => Object.values(v)).some((p) => p.peerDependencies),
  skipped: (c, bundlers) => bundlers.length > 0 && c.steps.filter((s) => s.run[0] === 'install' && s.edits.length > 0).length > 1
    && Object.values(c.packages).flatMap((v) => Object.values(v)).some((p) => p.os && deps(p).length > 0),
}[kind];
let found = 0;
for (let i = 0; found < Number(count) && i < 200000; i++) {
  const c = generateCase(`${base}-${i}`);
  const bundlers = Object.entries(c.packages).flatMap(([name, versions]) => Object.values(versions).filter((p) => p.$bundled && Object.keys(p.$bundled).length > 0).map((p) => ({ name, p })));
  if (!wanted(c, bundlers)) continue;
  found++;
  console.log(`${base}-${i}`);
}
