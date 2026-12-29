"""Run with two directories each containing the release examples packets and measure."""
import json
import os
import statistics
import subprocess
import sys
from pathlib import Path

def measure(cmd):
    with subprocess.Popen(cmd,stdout=subprocess.PIPE) as p:
        _,code,usage=os.wait4(p.pid,0)
        p.returncode=os.waitstatus_to_exitcode(code)
        if code:
            raise RuntimeError(f'exit {code}')
        return [*map(int,p.stdout.read().split()),usage.ru_maxrss,round(1e6*(usage.ru_utime+usage.ru_stime))]

labels = sys.argv[3:] or ['0.2.1', '0.3.0']
assert len(labels)==2 and len(set(labels))==2
data = {}
for name, args in [('flat',['packets']),('mixed',['packets','mixed'])]+[(m,['measure',m]) for m in ['ring','mkv','off','voice']]:
    runs = {label:[] for label in labels}
    pairs = list(zip(runs,sys.argv[1:3],strict=True))
    for i in range(9):
        for label,folder in (pairs if i%2==0 else pairs[::-1]):
            runs[label].append(measure([str(Path(folder).resolve()/args[0]),*args[1:]]))
    data[name]={label:dict(runs=seq,median=list(map(statistics.median,zip(*seq)))) for label,seq in runs.items()}
print(json.dumps(data,indent=1))
