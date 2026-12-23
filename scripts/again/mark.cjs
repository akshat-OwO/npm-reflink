const fs = require("node:fs");
const entry = (() => { try { return fs.realpathSync(process.argv[1] || ""); } catch { return ""; } })();
if (process.env.MARKS && entry.endsWith("/npm/bin/npm-cli.js")) {
  const seen = [["node start", Date.now() + (performance.now() % 1)]];
  const now = () => performance.timeOrigin + performance.now();
  seen[0][1] = now();
  globalThis.__m = (name) => seen.push([name, now()]);
  process.on("exit", () => {
    globalThis.__m("until exit handlers");
    fs.writeFileSync(process.env.MARKS, JSON.stringify(seen));
  });
} else globalThis.__m = () => {};
