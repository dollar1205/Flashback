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

def snapshot(app,kernel):
    # Current working set and private commit, not VRAM or peak memory.
    class Memory(ct.Structure):
        _fields_=[('size',ct.c_uint32),('faults',ct.c_uint32),
                  ('peak',ct.c_size_t),('working',ct.c_size_t),
                  ('pool',ct.c_size_t*4),('commit',ct.c_size_t),
                  ('peak_commit',ct.c_size_t),('private',ct.c_size_t)]
    mem=Memory()
    mem.size=ct.sizeof(mem)
    h=ct.c_void_p(int(app._handle))
    handles=ct.c_uint32()
    times=[ct.c_uint64() for _ in range(4)]
    if not kernel.K32GetProcessMemoryInfo(h,ct.byref(mem),mem.size):
        raise ct.WinError()
    if not kernel.GetProcessHandleCount(h,ct.byref(handles)):
        raise ct.WinError()
    if not kernel.GetProcessTimes(h,*[ct.byref(t) for t in times]):
        raise ct.WinError()
    return {'working_bytes':mem.working,'private_bytes':mem.private,'handles':handles.value,
            'cpu_ticks':times[2].value+times[3].value}

def tray(binary,version):
    kernel=ct.windll.kernel32
    kernel.CreateEventW.restype=ct.c_void_p
    event=ct.c_void_p(kernel.CreateEventW(None,1,0,f'Local\\Flashback.Ready.{os.getpid()}'))
    if not event:
        raise ct.WinError()
    try:
        kernel.ResetEvent(event)
        with tempfile.TemporaryDirectory() as tmp:
            env={**os.environ,'LOCALAPPDATA':tmp,'FLASHBACK_TRIAL_PID':str(os.getpid())}
            with subprocess.Popen([str(binary),'--tray'],env=env,cwd=tmp) as app:
                try:
                    assert kernel.WaitForSingleObject(event,20000)==0, 'tray was not ready'
                    time.sleep(2)
                    assert app.poll() is None
                    assert Path(tmp,'Flashback','settings.json').is_file()
                    print(version,'Windows tray acknowledged startup and remained alive')
                    try:
                        before=snapshot(app,kernel)
                        start=time.perf_counter()
                        time.sleep(8)
                        after=snapshot(app,kernel)
                        seconds=time.perf_counter()-start
                        used=after['cpu_ticks']-before['cpu_ticks']
                        print('TRAY_SAMPLE',version,json.dumps(dict(before=before,after=after,
                              cpu_ms=used/10000,seconds=round(seconds,3),cores=os.cpu_count())))
                    except (OSError,AttributeError) as err:
                        print('No timing counters:',err)
                    assert app.poll() is None
                finally:
                    if app.poll() is None:
                        app.terminate()
    finally:
        kernel.CloseHandle(event)

# Use the actual 0.3.0 binary, with the published, independently checked digest.
# Failure to retrieve this optional reference must never skip the release test.
if not ct.windll.user32.FindWindowW('Shell_TrayWnd',None):
    print('No Explorer tray on this Windows worker. Startup handshake skipped.')
else:
    if tag=='v0.4.0':
        with tempfile.TemporaryDirectory() as tmp:
            ref=Path(tmp,'Flashback.exe')
            previous=f'https://github.com/{repo}/releases/download/v0.3.0/Flashback.exe'
            try:
                with urlopen(Request(previous,headers={'User-Agent':'Flashback-Update'}),timeout=30) as r:
                    data=r.read(2875904+1)
                if sha256(data).hexdigest()=='3ea8c9e1eef0a8071de7c37838a1182da218137927ab5b80e6d65cd0beba1d63':
                    ref.write_bytes(data)
                    tray(ref,'v0.3.0')
                else:
                    print('Reference checksum mismatch, reference not started.')
            except (OSError,AssertionError) as err:
                print('Reference comparison unavailable:',err)
    tray(exe,tag)

# A copied Windows test binary acts as the installed app and its backup.
# Feed the real signed release, force trial failure and verify exact rollback.
import shutil
with tempfile.TemporaryDirectory() as tmp:
    folder=Path(tmp).resolve()
    app=folder/'Flashback.exe'
    shutil.copyfile(exe.parent.parent/'tests-win'/'flashback-tests.exe',app)
    shutil.copyfile(exe,folder/'candidate.exe')
    shutil.copyfile(verifier,folder/verifier.name)
    (folder/'proof.json').write_bytes(bundle)
    original=sha256(app.read_bytes()).digest()
    env={**os.environ,'LOCALAPPDATA':str(folder),'FB_TEST_HASH':digest}
    subprocess.run([str(app),'--exact','update::platform::signed_handoff_parent','--ignored'],
                   cwd=folder,env=env,check=True,timeout=90)
    for _ in range(450):
        if (folder/'rollback.ok').exists():
            break
        time.sleep(0.1)
    else:
        raise AssertionError('Installer did not confirm rollback')
    assert sha256(app.read_bytes()).digest()==original
    assert not list(folder.glob('*.pending.exe'))
    for backup in folder.glob('*.previous.exe'):
        for _ in range(100):
            try:
                backup.unlink()
                break
            except PermissionError:
                time.sleep(0.1)
print('Verified signed handoff, replacement after parent exit and rollback')
