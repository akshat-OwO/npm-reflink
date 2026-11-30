#!/usr/bin/env node
// Renders the README benchmark chart from a benchmarks/benchmark_<date>_<time>.json
// file. Writes an SVG next to it with the same basename.
//
//   node scripts/bench-chart.mjs benchmarks/benchmark_2026-11-29_1554.json

import { readFileSync, writeFileSync } from "node:fs";

const input = process.argv[2];
if (!input || !input.endsWith(".json")) {
  console.error("usage: node scripts/bench-chart.mjs <benchmark.json>");
  process.exit(1);
}
const data = JSON.parse(readFileSync(input, "utf8"));
const output = input.replace(/\.json$/, ".svg");

// Fixed series order. Colors follow the tool, never its rank. A series is drawn
// only when every filesystem has a value for it in both panels, so older JSON
// files without "npm-reflink-install" still render. Each series keeps its slot
// color either way. "npm-reflink" is labelled as `npm ci` only when the
// `npm install` series is drawn next to it.
const ALL_SERIES = [
  { key: "npm-reflink", label: "npm + npm-reflink", light: "#257de0", dark: "#338ced" },
  { key: "npm", label: "npm ci", light: "#f47230", dark: "#e76624" },
  { key: "pnpm", label: "pnpm", light: "#00b894", dark: "#00a888" },
  { key: "bun", label: "bun", light: "#f2a600", dark: "#d28e05" },
  { key: "npm-reflink-install", label: "npm install + npm-reflink", light: "#ee7fac", dark: "#e24d8b" },
];

const PANELS = [
  { key: "time", title: "Install time (seconds)", format: (v) => (v < 0.1 ? v.toFixed(3) : v.toFixed(2)) },
  { key: "disk", title: "New disk per worktree (MiB)", format: (v) => (v < 10 ? v.toFixed(1) : v.toFixed(0)) },
];

const SERIES = ALL_SERIES.map((s, slot) => ({ ...s, slot })).filter((s) =>
  data.filesystems.every((fs) => PANELS.every((p) => typeof fs[p.key][s.key] === "number")),
);
if (SERIES.some((s) => s.key === "npm-reflink-install")) {
  for (const s of SERIES) if (s.key === "npm-reflink") s.label = "npm ci + npm-reflink";
}
const isHooked = (s) => s.key.startsWith("npm-reflink");

const W = 880;
const PAD = 24;
const LABEL_W = 150;
const PANEL_GAP = 36;
const PANEL_W = (W - PAD * 2 - LABEL_W - PANEL_GAP) / 2;
const VALUE_ROOM = 44;
const BAR = 12;
const BAR_GAP = 2;
const GROUP_GAP = 22;
const TOP = 128;

const groupH = SERIES.length * BAR + (SERIES.length - 1) * BAR_GAP;
const plotH = data.filesystems.length * groupH + (data.filesystems.length - 1) * GROUP_GAP;
const H = TOP + plotH + 56;

const esc = (s) => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

function niceTicks(max) {
  // An all-zero panel still needs a positive axis to draw its zero bars on.
  if (!(max > 0)) return [0, 1];
  const raw = max / 5;
  const mag = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((s) => s >= raw);
  const ticks = [];
  for (let t = 0; t <= max + step * 0.001; t += step) ticks.push(Number(t.toFixed(10)));
  if (ticks[ticks.length - 1] < max) ticks.push(Number((ticks.length * step).toFixed(10)));
  return ticks;
}

// Square at the baseline, 4px rounded data end.
function barPath(x, y, w, h) {
  const r = Math.min(4, w, h / 2);
  return `M${x},${y}H${x + w - r}Q${x + w},${y} ${x + w},${y + r}V${y + h - r}Q${x + w},${y + h} ${x + w - r},${y + h}H${x}Z`;
}

const out = [];
out.push(
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" role="img" aria-labelledby="t d">`,
  `<title id="t">${esc(data.title)}</title>`,
  `<desc id="d">${esc(describe())}</desc>`,
  "<style>",
  "svg{--surface:#ffffff;--ink:#1f2328;--ink-2:#59636e;--grid:#e7e7e7;--axis:#c2c2c2;" +
    SERIES.map((s) => `--s${s.slot}:${s.light}`).join(";") +
    "}",
  "@media (prefers-color-scheme: dark){svg{--surface:#0d1117;--ink:#e6edf3;--ink-2:#9198a1;--grid:#262c36;--axis:#3d444d;" +
    SERIES.map((s) => `--s${s.slot}:${s.dark}`).join(";") +
    "}}",
  "text{font-family:system-ui,-apple-system,'Segoe UI',sans-serif;fill:var(--ink)}",
  ".t2{fill:var(--ink-2)}.num{font-variant-numeric:tabular-nums}",
  "</style>",
  `<rect width="${W}" height="${H}" rx="8" fill="var(--surface)"/>`,
  `<text x="${PAD}" y="${PAD + 14}" font-size="16" font-weight="600">${esc(data.title)}</text>`,
  `<text x="${PAD}" y="${PAD + 34}" font-size="12" class="t2">${esc(data.subtitle)}</text>`,
);

// Legend, in series order.
let lx = PAD;
for (const s of SERIES) {
  out.push(
    `<rect x="${lx}" y="${PAD + 48}" width="10" height="10" rx="2" fill="var(--s${s.slot})"/>`,
    `<text x="${lx + 16}" y="${PAD + 57}" font-size="12">${esc(s.label)}</text>`,
  );
  lx += 16 + s.label.length * 7 + 22;
}

// Filesystem labels, shared by both panels.
for (const [g, fs] of data.filesystems.entries()) {
  const gy = TOP + g * (groupH + GROUP_GAP);
  out.push(`<text x="${PAD}" y="${gy + groupH / 2 + 4}" font-size="12">${esc(fs.name)}</text>`);
}

for (const [p, panel] of PANELS.entries()) {
  const px = PAD + LABEL_W + p * (PANEL_W + PANEL_GAP);
  const plotW = PANEL_W - VALUE_ROOM;
  const max = Math.max(...data.filesystems.flatMap((fs) => SERIES.map((s) => fs[panel.key][s.key])));
  const ticks = niceTicks(max);
  const scale = (v) => (v / ticks[ticks.length - 1]) * plotW;

  out.push(`<text x="${px}" y="${TOP - 16}" font-size="12" font-weight="600">${esc(panel.title)}</text>`);
  for (const t of ticks) {
    const x = px + scale(t);
    out.push(
      `<line x1="${x}" x2="${x}" y1="${TOP - 6}" y2="${TOP + plotH + 6}" stroke="var(--grid)" stroke-width="1"/>`,
      `<text x="${x}" y="${TOP + plotH + 22}" font-size="11" text-anchor="middle" class="t2 num">${t}</text>`,
    );
  }
  out.push(`<line x1="${px}" x2="${px}" y1="${TOP - 6}" y2="${TOP + plotH + 6}" stroke="var(--axis)" stroke-width="1"/>`);

  for (const [g, fs] of data.filesystems.entries()) {
    const gy = TOP + g * (groupH + GROUP_GAP);
    for (const [i, s] of SERIES.entries()) {
      const v = fs[panel.key][s.key];
      const y = gy + i * (BAR + BAR_GAP);
      const w = Math.max(scale(v), 1.5);
      out.push(
        `<path d="${barPath(px, y, w, BAR)}" fill="var(--s${s.slot})"><title>${esc(`${fs.name}, ${s.label}: ${panel.format(v)}`)}</title></path>`,
        `<text x="${px + w + 5}" y="${y + BAR - 2}" font-size="10.5" class="num${isHooked(s) ? "" : " t2"}"${isHooked(s) ? ' font-weight="600"' : ""}>${panel.format(v)}</text>`,
      );
    }
  }
}

out.push(`<text x="${PAD}" y="${H - 12}" font-size="11" class="t2">${esc(data.footnote)}</text>`);
out.push("</svg>");
writeFileSync(output, out.join("\n") + "\n");
console.log(`wrote ${output}`);

function describe() {
  return data.filesystems
    .map((fs) =>
      `${fs.name}: ` +
      PANELS.map((p) => `${p.title}: ` + SERIES.map((s) => `${s.label} ${p.format(fs[p.key][s.key])}`).join(", ")).join("; "),
    )
    .join(". ");
}
