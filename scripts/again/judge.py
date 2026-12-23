import json, random, statistics as st, sys

random.seed(1382)


def interval(setups, draws=4000):
    seen = []
    for _ in range(draws):
        picked = random.choices(setups, k=len(setups))
        seen.append(st.median([d for s in picked for d in random.choices(s, k=len(s))]))
    seen.sort()
    return seen[int(draws * 0.025)], seen[int(draws * 0.975) - 1]


for name in sys.argv[1:]:
    data = json.load(open(name))
    for kind in dict.fromkeys(one["kind"] for one in data["installs"]):
        cells = {}
        for one in data["installs"]:
            if one["kind"] == kind:
                cells.setdefault(one["setup"], {}).setdefault(one["round"], {})[one["arm"]] = one
        rounds = [r for s in cells.values() for r in s.values()]
        print(f"\n{data['name']} {kind}: {len(rounds)} rounds, {len(cells)} setups")
        arms = list(rounds[0])
        builds = sorted(a for a in arms if not a.startswith("plain"))
        for arm in ["plain", "plain-again", *builds]:
            print(f"  {arm:12} median {st.median(r[arm]['ms'] for r in rounds):.1f} ms, cpu mean {st.mean(r[arm]['cpu'] for r in rounds):.0f} ms")
        for arm, base in [("plain-again", "plain"), *((b, "plain") for b in builds), *((a, b) for a in builds for b in builds if a < b)]:
            setups = [[r[arm]["ms"] - r[base]["ms"] for r in s.values()] for s in cells.values()]
            flat = [d for s in setups for d in s]
            low, high = interval(setups)
            size = st.median(r[base]["ms"] for r in rounds)
            print(f"  {arm} - {base}: median {st.median(flat):+.1f} ms ({st.median(flat) / size:+.1%}) [{low:+.1f}, {high:+.1f}]")
