import json,sys,statistics as st
d=json.load(open(sys.argv[1])); med=st.median
A={a['label']:a['runs'][int(sys.argv[2]) if len(sys.argv)>2 else 0:] for a in d}
for l,rs in A.items(): print(l,'n',len(rs),'wall',round(med(r['wall'] for r in rs),1), *(['cpu(user,sys) ms',round(med(r['cpu']['user'] for r in rs)/1e3,1),round(med(r['cpu']['system'] for r in rs)/1e3,1)] if 'cpu' in rs[0] else []))
if 'marks' in d[0]['runs'][0]:
  for l,rs in A.items():
    print('==',l); print(f"  boot {med(r['boot'] for r in rs):.1f}")
    names=[m[0] for m in rs[0]['marks']]; seen={}; keys=[]
    for n in names: seen[n]=seen.get(n,0)+1; keys.append((n,seen[n]))
    rows=[]
    for r in rs:
      s={}; row={}; p=[0,0,0,0]
      for m in r['marks']:
        s[m[0]]=s.get(m[0],0)+1; row[(m[0],s[m[0]])]=(m[1]-p[1],m[2]-p[2],m[1]); p=m
      rows.append(row)
    for k in keys:
      v=[r[k] for r in rows if k in r]
      if v and med(x[0] for x in v)>=0.3: print(f"  +{med(x[0] for x in v):6.1f}  load {med(x[1] for x in v):6.1f}  at {med(x[2] for x in v):6.1f}  {k[0]}")
    print(f"  after exit mark {med(r['after'] for r in rs):.1f}   load total {med(r['marks'][-1][2] for r in rs):.1f} modules {rs[0]['marks'][-1][3]}")
