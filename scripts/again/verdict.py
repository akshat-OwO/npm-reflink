import glob, json, random, re, statistics as st, sys

random.seed(1382)
KINDS = ["fresh", "first", "second", "later"]
ORDER = ["fast:add", "fastmid:add", "peer:install", "peermid:install", "nolock:install", "nolockmid:install", "fastmid:install", "fastmid:ci"]
VERSIONS = ["10.9.11", "11.21.3", "12.2.3"]


def interval(setups, draws=3000):
    seen = sorted(
        st.median([d for s in random.choices(setups, k=len(setups)) for d in random.choices(s, k=len(s))])
        for _ in range(draws)
    )
    return seen[int(draws * 0.025)], seen[int(draws * 0.975) - 1]


rows = {}
for number, name in enumerate(sorted(glob.glob(sys.argv[1] + "/**/*.json", recursive=True))):
    npm = re.search(r"npm-([\d.]+)/", name).group(1)
    data = json.load(open(name))
    for one in data["installs"]:
        rows.setdefault((data["name"], npm, one["kind"]), {}).setdefault((number, one["setup"]), {}).setdefault(one["round"], {})[one["arm"]] = one["ms"]

keys = [(s, n, k) for s in ORDER for n in VERSIONS for k in KINDS if (s, n, k) in rows]
known = ["nofill", "detached", "always", "more", "most", "main", "v060", "plain-again"]
seen = {arm for setups in rows.values() for s in setups.values() for r in s.values() for arm in r}
arms = [arm for arm in known if arm in seen]


def difference(key, arm, base):
    setups = [[r[arm] - r[base] for r in s.values() if arm in r and base in r] for s in rows[key].values()]
    setups = [s for s in setups if s]
    low, high = interval(setups)
    return st.median([d for s in setups for d in s]), low, high


found = {(key, arm, base): difference(key, arm, base) for key in keys for arm in arms for base in ("plain", "v060", "main") if arm != base}
show = lambda d: f"{d[0]:+.0f} [{d[1]:+.0f}, {d[2]:+.0f}]"

print("## Rows that break the rule (whole interval above zero), then rows with a median above zero\n")
for arm in arms:
    for base in ("plain", "v060"):
        if arm == base:
            continue
        for title, test in (("slower", lambda d: d[1] > 0), ("unclear", lambda d: d[1] <= 0 < d[0])):
            hits = [(key, found[key, arm, base]) for key in keys if test(found[key, arm, base])]
            print(f"{arm} - {base}, {title}: {len(hits)} of {len(keys)}")
            if title == "slower" or arm in ("always", "most", "detached"):
                for key, d in hits:
                    print("   ", *key, show(d))
for base in ("plain", "v060", "main"):
    print(f"\n## Against {base}\n\n| install | npm | kind | {base} ms | " + " | ".join(a for a in arms if a != base) + " |")
    print("|---" * (4 + len([a for a in arms if a != base])) + "|")
    for key in keys:
        size = st.median(r[base] for s in rows[key].values() for r in s.values())
        print(f"| {' | '.join(key)} | {size:.0f} | " + " | ".join(show(found[key, a, base]) for a in arms if a != base) + " |")
