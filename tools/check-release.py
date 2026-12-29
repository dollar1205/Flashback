"""Check a tagged, attested build in an isolated GitHub-hosted Windows job."""
from pathlib import Path
from hashlib import sha256
import ctypes as ct
import json
import os
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen

tag=os.environ['GITHUB_REF_NAME']
repo=os.environ['GITHUB_REPOSITORY']
exe=Path('Flashback.exe').resolve()
verifier=Path('FlashbackVerify.exe').resolve()
for line in Path('SHA256SUMS.txt').read_text().splitlines():
    checksum,name=line.split()
    assert Path(name).name==name and sha256(Path(name).read_bytes()).hexdigest()==checksum
digest=sha256(exe.read_bytes()).hexdigest()
pinned=sha256(verifier.read_bytes()).hexdigest()
assert pinned.encode() in exe.read_bytes(), 'missing verifier pin in recorder'
url=f'https://api.github.com/repos/{repo}/attestations/sha256:{digest}'

def check(file,ref,payload):
    return subprocess.run([str(verifier),str(file),ref,digest],input=payload,
                          stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=30)

for pause in (0,3,10,20,30,45):
    time.sleep(pause)
    try:
        with urlopen(Request(url,headers={'User-Agent':'Flashback-Update'}),timeout=20) as r:
            bundle=r.read(2*1024*1024+1)
        assert len(bundle)<=2*1024*1024
        if json.loads(bundle)['attestations']:
            result=check(exe,tag,bundle)
            if result.returncode==0:
                break
            print(result.stderr.decode(errors='replace')[:300])
    except (OSError,ValueError) as err:
        print(err)
else:
    raise SystemExit('Windows verifier could not verify public build attestation')
assert check(exe,'v0.0.0',bundle).returncode != 0
with tempfile.TemporaryDirectory() as tmp:
    candidate=Path(tmp)/'changed.exe'
    candidate.write_bytes(exe.read_bytes()+b'!')
    assert check(candidate,tag,bundle).returncode != 0
print('Windows verifier accepted signed build, rejected wrong tag and changed bytes')
# Exercise the actual startup handshake. A Windows worker without Explorer
# cannot create a notification icon, so explicitly report that case.
if not ct.windll.user32.FindWindowW('Shell_TrayWnd',None):
    print('No Explorer tray on this Windows worker. Startup handshake skipped.')
else:
    kernel=ct.windll.kernel32
    kernel.CreateEventW.restype=ct.c_void_p
    event=ct.c_void_p(kernel.CreateEventW(None,1,0,f'Local\\Flashback.Ready.{os.getpid()}'))
    if not event:
        raise ct.WinError()
    try:
        with tempfile.TemporaryDirectory() as tmp:
            environment={**os.environ,'LOCALAPPDATA':tmp,'FLASHBACK_TRIAL_PID':str(os.getpid())}
            with subprocess.Popen([str(exe),'--tray'],env=environment) as app:
                try:
                    assert kernel.WaitForSingleObject(event,20000)==0, 'tray was not ready'
                    time.sleep(2)
                    assert app.poll() is None
                    assert Path(tmp,'Flashback','settings.json').is_file()
                    print('Windows tray acknowledged startup and remained alive')
                finally:
                    if app.poll() is None:
                        app.terminate()
    finally:
        kernel.CloseHandle(event)
