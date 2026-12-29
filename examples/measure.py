import os,sys,subprocess,statistics,json
p=sys.argv[1]
for mode in ['ring','off','voice']+sys.argv[2:]:
 r=[]
 for _ in range(7):
  c=subprocess.Popen([p,mode],stdout=subprocess.PIPE)
  _,code,stat=os.wait4(c.pid,0)
  assert not code,code
  c.returncode=0
  r.append([*map(int,c.stdout.read().split()),stat.ru_maxrss,round((stat.ru_utime+stat.ru_stime)*1e6)])
 print(mode,[statistics.median(a) for a in zip(*r)],flush=True)
