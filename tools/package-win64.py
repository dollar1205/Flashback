"""Create one portable ZIP and standalone update assets. Run from the repo root."""
from hashlib import sha256
from pathlib import Path
from zipfile import ZipFile, ZIP_DEFLATED
import tomllib

version = tomllib.loads(Path('Cargo.toml').read_text())['package']['version']
dist = Path('dist')
release = dist / f'Flashback-{version}-Win64.zip'
(dist/'notes.md').write_bytes(Path(f'releases/v{version}.md').read_bytes())
executables = [dist/'Flashback.exe',dist/'FlashbackVerify.exe']
def check(path):
    return f"{sha256(path.read_bytes()).hexdigest()}  {path.name}\n"

checks = ''.join(map(check,executables))
with ZipFile(release,'w',compression=ZIP_DEFLATED,compresslevel=9) as z:
    for exe in executables:
        assert exe.read_bytes()[:2] == b'MZ'
        z.write(exe,'Flashback/'+exe.name)
    for filename in ('СТАРТ.txt','LICENSE','README.md','PERFORMANCE.md','docs/Rust-Library.html',
                     'docs/Rust-MIT.txt','docs/THIRD_PARTY.txt','docs/Verifier-Licenses.txt'):
        z.write(filename,'Flashback/'+filename)
    z.writestr('Flashback/docs/SHA256.txt', checks)
with ZipFile(release) as z:
    assert z.testzip() is None
    for exe in executables:
        assert z.read('Flashback/'+exe.name)==exe.read_bytes()
(dist/'SHA256SUMS.txt').write_text(checks+check(release),encoding='ascii')
