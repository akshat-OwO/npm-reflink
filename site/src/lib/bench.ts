import data from "../data/benchmarks.json";

export type Tool = "npm-reflink" | "npm" | "pnpm" | "bun";
export type Timing = { mean: number; stddev: number };
export type Row = Partial<Record<Tool, Timing>>;

// Scenario names from scripts/bench.sh, in the order a user meets them, with what each one is.
export const SCENARIOS = [
  { id: "cold", name: "Clean CI install", detail: "Lockfile, empty cache" },
  { id: "cold-nolock", name: "New project", detail: "No lockfile, empty cache" },
  { id: "warm-worktree", name: "Fresh clone", detail: "Lockfile, warm cache" },
  { id: "warm-nolock", name: "Fresh clone, no lockfile", detail: "Warm cache" },
  { id: "repeat", name: "Install again", detail: "Nothing changed" },
  { id: "update", name: "Add dependencies", detail: "Eight new packages" },
] as const;

export const PROJECTS: Record<string, string> = {
  typescript: "TypeScript",
  t3: "create-t3-app",
  vscode: "VS Code",
  gutenberg: "Gutenberg",
};

export type Filesystem = {
  id: string;
  label: string;
  machine: string;
  projects: Record<string, Record<string, Row>>;
};

export const bench = data as {
  generated: string;
  runUrl: string | null;
  commit: string | null;
  versions: { npmReflink: string | null; node: string; npm: string; pnpm: string; bun: string };
  registry: { mode: string; rttMs?: number; bandwidthMbit?: number };
  filesystems: Filesystem[];
};

export type Compare = {
  // How many times faster npm-reflink is than the rival: above 1 is faster, below 1 slower.
  ratio: number;
  // "faster", "slower", or "same" when the two are within 5% of each other.
  verdict: "faster" | "slower" | "same";
  // The ratio as people read it: "6.1×" faster or slower.
  times: string;
};

export function compare(reflink: Timing, rival: Timing): Compare {
  const ratio = rival.mean / reflink.mean;
  const verdict = ratio > 1.05 ? "faster" : ratio < 1 / 1.05 ? "slower" : "same";
  const factor = ratio >= 1 ? ratio : 1 / ratio;
  return { ratio, verdict, times: `${formatFactor(factor)}×` };
}

function formatFactor(f: number): string {
  if (f >= 10) return f.toFixed(0);
  return f.toFixed(1);
}

export function seconds(t: number): string {
  if (t < 1) return `${Math.round(t * 1000)} ms`;
  if (t < 10) return `${t.toFixed(2)} s`;
  return `${t.toFixed(1)} s`;
}

export function measuredOn(): string {
  return new Date(bench.generated).toLocaleDateString("en-US", {
    year: "numeric",
    month: "long",
    day: "numeric",
    timeZone: "UTC",
  });
}

export function results(row: Row, scenario: string) {
  const max = Math.max(...Object.values(row).map((timing) => timing.mean));
  const reference = row["npm-reflink"]!;
  const npm = row.npm && compare(reference, row.npm);
  const detail = SCENARIOS.find((s) => s.id === scenario)?.detail;
  return {
    factor: !npm ? seconds(reference.mean) : npm.verdict === "same" ? "≈1×" : npm.times,
    caption: !npm ? "npm-reflink" : npm.verdict === "same" ? "about even with npm" : npm.verdict + " than npm",
    detail: detail + " · Mean time · Lower is better",
    entry(tool: Tool) {
      const timing = row[tool];
      if (!timing) return null;
      const result = compare(reference, timing);
      const same = result.verdict === "same";
      return {
        width: (timing.mean / max) * 100 + "%",
        time: seconds(timing.mean),
        title: "Standard deviation ± " + seconds(timing.stddev),
        verdict: tool === "npm-reflink" ? undefined : result.verdict,
        comparison: tool === "npm-reflink" ? "npm-reflink is" : same ? "≈1× · even" : result.times + " " + result.verdict,
        label: tool === "npm-reflink" ? "" : "npm-reflink is " + (same ? "about even with " : result.times + " " + result.verdict + " than ") + tool,
      };
    },
  };
}
