import os, sys, time
# threads.py <pid...>: CPU per thread name over 10 s, as % of one core
T = os.sysconf("SC_CLK_TCK")
def snap():
    d = {}
    for pid in sys.argv[1:]:
        comm0 = open(f"/proc/{pid}/comm").read().strip()
        for t in os.listdir(f"/proc/{pid}/task"):
            try:
                f = open(f"/proc/{pid}/task/{t}/stat").read().rsplit(")", 1)[1].split()
                name = comm0 + ":" + open(f"/proc/{pid}/task/{t}/comm").read().strip()
                d[(name, t)] = int(f[11]) + int(f[12])
            except OSError:
                pass
    return d
a = snap(); time.sleep(10); b = snap()
agg = {}
for k, v in b.items():
    n = k[0].rstrip("0123456789")
    agg[n] = agg.get(n, 0) + v - a.get(k, v)
for n, v in sorted(agg.items(), key=lambda x: -x[1])[:10]:
    print(f"{v / T / 10 * 100:6.1f}%  {n}")
