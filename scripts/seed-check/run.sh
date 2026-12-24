#!/usr/bin/env bash
set -uo pipefail
W=$RUNNER_TEMP/w; OUT=$RUNNER_TEMP/results; mkdir -p "$W" "$OUT"
for v in $VERSIONS; do npm install --silent --prefix "$W/npm-$v" --no-audit --no-fund "npm@$v"; done
if [ "$KIND" = timing ]; then node scripts/seed-check/timing.mjs "$W" 30 $VERSIONS | tee -a "$OUT/timing.txt" "$GITHUB_STEP_SUMMARY"; exit; fi
if [ "$KIND" = timecases ]; then node scripts/seed-check/timecase.mjs "$W" 25 "$(ls scripts/seed-check/timecases/*.json | paste -sd,)" $VERSIONS | tee -a "$OUT/timing.txt" "$GITHUB_STEP_SUMMARY"; exit; fi
one() { # out-name bin npm args...
  local o=$1 b=$2 v=$3; shift 3
  node scripts/generated-parity/run.mjs --no-shrink --jobs 4 --bin "$W/bin/$b" --npm-bin "$W/npm-$v/node_modules/.bin" --out "$OUT/$o" --work-dir "$W/work-$RANDOM$RANDOM" "$@" > "$OUT/$o.log" 2>&1
}
{
echo "## Cases"; echo '```text'
for f in scripts/seed-check/$KIND/*.json; do n=$(basename "$f" .json); v=${n##*__}
  for b in v060 main fix; do o="case-$n-$b"; one "$o" "$b" "$v" --case "$f"
    echo "$n $b: $(grep 'projects:' "$OUT/$o.log" | tail -1) $(grep -E '^seed .*differs' "$OUT/$o.log" | sort -u | grep -oE 'step [0-9]+ differs \([a-z-]+' ) $(grep -E '^  \[' "$OUT/$o.log" | sort -u | grep -oE '^  \[[a-z -]+\]' | sort | uniq -c | tr '\n' ' ')"
  done; done
echo '```'; echo "## Survey"; echo '```text'
survey() { local b=$1 v=$2 f=$3 n; n=$(basename "$f" .json); one "survey-$n-$b-$v" "$b" "$v" --case "$f"
  grep -q '\*\*1 identical' "$OUT/survey-$n-$b-$v.log" || echo "$n $v $b $(grep -E '^  \[' "$OUT/survey-$n-$b-$v.log" | sort -u | head -2 | cut -c1-150 | tr '\n' ' ')"; }
export -f one survey; export W OUT
for v in $VERSIONS; do for f in scripts/seed-check/survey/*.json; do for b in main fix; do echo "$b $v $f"; done; done; done | xargs -P4 -L1 bash -c 'survey "$@"' _ | sort
echo '```'; echo "## Aimed"; echo '```text'
if [ "$KIND" = links ]; then for i in $(seq 0 119); do echo "links-$GITHUB_RUN_ID-$i"; done > "$OUT/aimed.txt"; else
{ for k in flags skipped; do node scripts/seed-check/aim.mjs $k 60 "aim-$k-$GITHUB_RUN_ID"; done; node scripts/seed-check/aim.mjs skipped 60 aim-51463191102; for i in $(seq 0 69); do echo "levels-$GITHUB_RUN_ID-$i"; done; } > "$OUT/aimed.txt"; fi
A=(); while read -r s; do A+=(--seed "$s"); done < "$OUT/aimed.txt"
for v in $VERSIONS; do one "aim-fix-$v" fix "$v" "${A[@]}"; echo "$v fix: $(grep 'projects:' "$OUT/aim-fix-$v.log" | tail -1)"
  D=(); for s in $(grep -oE '^seed [^ ,]+' "$OUT/aim-fix-$v.log" | cut -d' ' -f2 | sort -u); do D+=(--seed "$s"); done
  one "aim-main-$v" main "$v" "${A[@]}"; echo "$v main: $(grep 'projects:' "$OUT/aim-main-$v.log" | tail -1)"
  for b in fix main; do grep -E '^seed .*differs|^  \[' "$OUT/aim-$b-$v.log" | cut -c1-170 | awk '/^seed/{n=0} n++<4' | sed "s/^/$b /" | sort -u; done
done
echo '```'
} | tee -a "$GITHUB_STEP_SUMMARY" "$OUT/overview.txt"
