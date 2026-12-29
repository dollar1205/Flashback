"""Alternating Linux benchmark, two executable paths (old and new)."""
import json
import os
import statistics
import subprocess
import sys

old, new = sys.argv[1:]
results = {}
for mode in ['ring','off','voice','dynamics','mkv']:
    pair = mode in ['ring','off','voice']
    paths = [('before',old),('after',new)] if pair else [('after',new)]
    runs = {label:[] for label,_ in paths}
    for i in range(7):
        for label,program in (paths if i % 2 == 0 else paths[::-1]):
            with subprocess.Popen([program,mode],stdout=subprocess.PIPE) as p:
                _,code,usage = os.wait4(p.pid,0)
                p.returncode = os.waitstatus_to_exitcode(code)
                assert not code,code
                runs[label].append([*map(int,p.stdout.read().split()),usage.ru_maxrss,
                                    round((usage.ru_utime+usage.ru_stime)*1e6)])
    for name, samples in runs.items():
        results[name+'_'+mode] = {'runs':samples,'median':[statistics.median(c) for c in zip(*samples)]}
print(json.dumps(results,indent=2))
