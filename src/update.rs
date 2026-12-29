// Only the stable channel of this repository. No remote script or URL is executed.
use serde::Deserialize;
use std::{fs, io, path::Path};
const REPO: &str = "dollar1205/Flashback";
const FILE: &str = "Flashback.exe";
const VERSION: &str = env!("CARGO_PKG_VERSION");
#[derive(Deserialize)]
struct Metadata {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}
#[derive(Debug, Clone)]
pub struct Release {
    pub tag: String,
    pub lines: Vec<String>,
    pub file: Option<Download>,
}
#[derive(Debug, Clone)]
pub struct Download {
    tag: String,
    path: String,
    bytes: usize,
    sha: String,
}
fn version(t: &str) -> Option<[u32; 3]> {
    let mut n = t.split('.');
    let mut v = [0; 3];
    for value in &mut v {
        let s = n.next()?;
        *value = s.parse().ok()?;
        if value.to_string() != s {
            return None;
        }
    }
    n.next().is_none().then_some(v)
}
fn wrap(s: &str) -> Vec<String> {
    let mut result = vec![];
    for line in s.lines() {
        let mut buf = String::new();
        let mut count = 0;
        for ch in line.trim().chars().filter(|c| !c.is_control()) {
            if count >= 46 {
                result.push(std::mem::take(&mut buf));
                count = 0;
            }
            buf.push(ch);
            count += 1;
        }
        if !buf.is_empty() {
            result.push(buf);
        }
    }
    if result.is_empty() {
        result.push("Описание отсутствует.".into())
    }
    result
}
fn parse(data: &[u8]) -> Result<Option<Release>, String> {
    let m: Metadata = serde_json::from_slice(data).map_err(|_| "Некорректный ответ GitHub.")?;
    let tag = m.tag_name;
    let v = tag
        .strip_prefix('v')
        .and_then(version)
        .ok_or("Неизвестный формат версии.")?;
    if m.draft || m.prerelease || v <= version(VERSION).ok_or("Неверная версия приложения.")?
    {
        return Ok(None);
    }
    let path = format!("/{REPO}/releases/download/{tag}/{FILE}");
    let file = m.assets.into_iter().find(|a| a.name == FILE).and_then(|a| {
        let sha = a.digest?.strip_prefix("sha256:")?.to_owned();
        if !(65536..=32 * 1024 * 1024).contains(&a.size)
            || sha.len() != 64
            || !sha.bytes().all(|b| b.is_ascii_hexdigit())
            || a.browser_download_url != format!("https://github.com{path}")
        {
            return None;
        }
        Some(Download {
            tag: tag.clone(),
            path,
            bytes: a.size as usize,
            sha,
        })
    });
    Ok(Some(Release {
        tag,
        lines: wrap(m.body.as_deref().unwrap_or_default()),
        file,
    }))
}
// The last step runs only once recording, hotkeys, tray and the single-instance
// lock are released. Never overwrite a backup from an earlier interrupted trial.
fn swap(
    target: &Path,
    stage: &Path,
    old: &Path,
    trial: impl FnOnce(&Path) -> bool,
) -> io::Result<bool> {
    if old.try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(target, old)?;
    if fs::rename(stage, target).is_ok() {
        if trial(target) {
            return Ok(true);
        }
        fs::rename(target, stage)?;
    }
    fs::rename(old, target)?;
    Ok(false)
}
#[cfg(windows)]
pub use platform::*;
#[cfg(windows)]
mod platform {
    use super::*;
    use crate::system::wide;
    use std::{
        fs::OpenOptions,
        io::{Read, Write},
        os::windows::{fs::OpenOptionsExt, process::CommandExt},
        path::PathBuf,
        process::{Command, Stdio},
        ptr::{null, null_mut},
        sync::mpsc::{channel, Receiver},
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::*,
        Security::Cryptography::*,
        System::Threading::*,
        UI::WindowsAndMessaging::{MessageBoxW, PostMessageW, MB_ICONERROR},
    };
    pub const READY: u32 = 0x8000 + 67;
    const READY_PID: &str = "FLASHBACK_TRIAL_PID";
    extern "C" {
        fn release_get(
            binary: i32,
            path: *const u16,
            dest: *mut u8,
            limit: u32,
            used: *mut u32,
        ) -> i32;
    }
    fn get(path: &str, size: usize, binary: bool) -> Result<Vec<u8>, String> {
        let mut buf = vec![0; size + 1];
        let mut n = 0;
        match unsafe {
            release_get(
                binary.into(),
                wide(path).as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut n,
            )
        } {
            200 => {
                buf.truncate(n as usize);
                Ok(buf)
            }
            404 if !binary => Err("В GitHub пока нет доступного релиза.".into()),
            -1 => Err("Не удалось получить данные по HTTPS.".into()),
            code => Err(format!("GitHub · HTTP {code}")),
        }
    }
    fn matches(data: &[u8], d: &Download) -> bool {
        if data.len() != d.bytes || !data.starts_with(b"MZ") {
            return false;
        }
        let mut sha = [0u8; 32];
        unsafe {
            let mut h = null_mut();
            if BCryptOpenAlgorithmProvider(&mut h, BCRYPT_SHA256_ALGORITHM, null(), 0) < 0 {
                return false;
            }
            let ok = BCryptHash(
                h,
                null(),
                0,
                data.as_ptr(),
                data.len() as u32,
                sha.as_mut_ptr(),
                32,
            ) >= 0;
            BCryptCloseAlgorithmProvider(h, 0);
            ok && sha
                .iter()
                .zip(d.sha.as_bytes().chunks_exact(2))
                .all(|(byte, t)| {
                    std::str::from_utf8(t)
                        .ok()
                        .and_then(|s| u8::from_str_radix(s, 16).ok())
                        == Some(*byte)
                })
        }
    }
    fn verify(path: &Path, tag: &str) -> Result<(), String> {
        let gh = PathBuf::from(std::env::var_os("ProgramFiles").ok_or("Нет Program Files.")?)
            .join("GitHub CLI")
            .join("gh.exe");
        let mut child = Command::new(gh)
            .args(["attestation", "verify"])
            .arg(path)
            .args([
                "--repo",
                REPO,
                "--signer-workflow",
                &format!("{REPO}/.github/workflows/release.yml"),
                "--source-ref",
                &format!("refs/tags/{tag}"),
                "--deny-self-hosted-runners",
            ])
            .env("GH_HOST", "github.com")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .creation_flags(0x08000000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Нужен GitHub CLI в Program Files и вход через gh auth login.")?;
        let until = Instant::now() + Duration::from_secs(90);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(200)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        "GitHub CLI не подтвердил сборку. Проверьте вход и аттестацию.".into(),
                    );
                }
            }
        }
    }
    pub struct Staged {
        target: PathBuf,
        path: PathBuf,
        guard: Option<fs::File>,
        manifest: Download,
    }
    impl Drop for Staged {
        fn drop(&mut self) {
            self.guard.take();
            let _ = fs::remove_file(&self.path);
        }
    }
    fn lock(path: &Path, d: &Download) -> io::Result<fs::File> {
        let mut file = OpenOptions::new().read(true).share_mode(1).open(path)?;
        let mut contents = Vec::with_capacity(d.bytes);
        (&mut file)
            .take(d.bytes as u64 + 1)
            .read_to_end(&mut contents)?;
        if !matches(&contents, d) {
            return Err(io::Error::other("SHA-256 не совпадает."));
        }
        Ok(file)
    }
    fn download(d: Download) -> Result<Staged, String> {
        let data = get(&d.path, d.bytes, true)?;
        if !matches(&data, &d) {
            return Err("Размер или SHA-256 файла не совпадает.".into());
        }
        let target = std::env::current_exe().map_err(|e| e.to_string())?;
        let path = target.with_extension(format!("{}.pending.exe", std::process::id()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .map_err(|_| "Нет доступа к папке программы или уже есть временный файл.")?;
        let mut stage = Staged {
            target,
            path,
            guard: None,
            manifest: d,
        };
        let wrote = file.write_all(&data).and_then(|_| file.sync_all());
        drop(file);
        drop(data);
        wrote.map_err(|e| e.to_string())?;
        stage.guard = Some(lock(&stage.path, &stage.manifest).map_err(|e| e.to_string())?);
        verify(&stage.path, &stage.manifest.tag)?;
        Ok(stage)
    }
    pub enum ResultKind {
        Checked(Option<Release>),
        Verified(Staged),
    }
    pub struct Job {
        pub auto: bool,
        pub rx: Receiver<Result<ResultKind, String>>,
    }
    pub fn start(hwnd: HWND, auto: bool, item: Option<Download>) -> Result<Job, String> {
        let window = hwnd as usize;
        let (tx, rx) = channel();
        thread::Builder::new()
            .name("release".into())
            .spawn(move || {
                let answer = match item {
                    Some(d) => download(d).map(ResultKind::Verified),
                    None => get(
                        &format!("/repos/{REPO}/releases/latest"),
                        1024 * 1024,
                        false,
                    )
                    .and_then(|b| parse(&b))
                    .map(ResultKind::Checked),
                };
                if tx.send(answer).is_ok() {
                    unsafe {
                        PostMessageW(window as HWND, READY, 0, 0);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Job { auto, rx })
    }
    fn event(pid: u32) -> Vec<u16> {
        wide(&format!("Local\\Flashback.Ready.{pid}"))
    }
    pub fn acknowledge() -> bool {
        let Some(id) = std::env::var(READY_PID)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            return false;
        };
        unsafe {
            let h = OpenEventW(EVENT_MODIFY_STATE, 0, event(id).as_ptr());
            if !h.is_null() {
                SetEvent(h);
                CloseHandle(h);
            }
        }
        true
    }
    fn trial(target: &Path, d: &Download) -> bool {
        let Ok(_guard) = lock(target, d) else {
            return false;
        };
        let id = std::process::id();
        unsafe {
            let evt = CreateEventW(null(), 1, 0, event(id).as_ptr());
            if evt.is_null() {
                return false;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(evt);
                return false;
            }
            let mut valid = false;
            if let Ok(mut child) = Command::new(target).env(READY_PID, id.to_string()).spawn() {
                use std::os::windows::io::AsRawHandle;
                let handles = [child.as_raw_handle(), evt];
                valid = WaitForMultipleObjects(2, handles.as_ptr(), 0, 20000) == WAIT_OBJECT_0 + 1
                    && WaitForSingleObject(handles[0], 2000) == WAIT_TIMEOUT;
                if !valid {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            CloseHandle(evt);
            valid
        }
    }
    pub fn install(mut s: Staged) {
        let backup = s
            .target
            .with_extension(format!("{}.previous.exe", std::process::id()));
        s.guard.take();
        let result = swap(&s.target, &s.path, &backup, |p| trial(p, &s.manifest));
        if matches!(result, Ok(true)) {
            return;
        }
        let restored = !backup.exists() || matches!(result, Ok(false));
        let text = if restored {
            "Обновление отменено. Запускается прежняя версия."
        } else {
            "Установка не завершена. Проверьте резервную копию рядом с программой."
        };
        unsafe {
            MessageBoxW(
                null_mut(),
                wide(text).as_ptr(),
                wide("Flashback").as_ptr(),
                MB_ICONERROR,
            );
        }
        if restored {
            let _ = Command::new(&s.target)
                .env_remove(READY_PID)
                .arg("--rollback")
                .spawn();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn item(tag: &str, url: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"tag_name":tag,"draft":false,"prerelease":false,"body":"Исправления\nПроверка","assets":[{"name":FILE,"size":1800000,"digest":format!("sha256:{}","1".repeat(64)),"browser_download_url":format!("https://{url}/{REPO}/releases/download/{tag}/{FILE}")}]})).unwrap()
    }
    #[test]
    fn rejects_untrusted_and_old() {
        assert!(parse(&item("v0.1.0", "github.com")).unwrap().is_none());
        assert!(parse(&item("v3.0.0/../", "github.com")).is_err());
        assert!(parse(&item("v9.0.0", "other.test"))
            .unwrap()
            .unwrap()
            .file
            .is_none());
        let r = parse(&item("v9.0.0", "github.com")).unwrap().unwrap();
        assert!(r.file.is_some());
        assert_eq!(r.lines.len(), 2);
        assert!(version("1.02.3").is_none());
    }
    #[test]
    fn rejects_missing_or_malformed_digest() {
        let mut m: serde_json::Value =
            serde_json::from_slice(&item("v9.9.9", "github.com")).unwrap();
        for d in [
            serde_json::Value::Null,
            serde_json::json!("sha256:1234"),
            serde_json::json!(format!("sha256:{}", "z".repeat(64))),
        ] {
            m["assets"][0]["digest"] = d;
            assert!(parse(&serde_json::to_vec(&m).unwrap())
                .unwrap()
                .unwrap()
                .file
                .is_none());
        }
        m["prerelease"] = serde_json::json!(true);
        assert!(parse(&serde_json::to_vec(&m).unwrap()).unwrap().is_none());
    }
    #[test]
    fn recover_after_failed_start() {
        let dir = std::env::temp_dir().join(format!("flashback-swap-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let t = dir.join(FILE);
        let s = dir.join("new");
        let b = dir.join("old");
        fs::write(&t, "good").unwrap();
        fs::write(&s, "trial").unwrap();
        assert!(!swap(&t, &s, &b, |_| false).unwrap());
        assert_eq!(fs::read(&t).unwrap(), b"good");
        assert!(swap(&t, &s, &b, |_| true).unwrap());
        assert_eq!(fs::read(&b).unwrap(), b"good");
        assert_eq!(fs::read(&t).unwrap(), b"trial");
        assert!(swap(&t, &s, &b, |_| true).is_err());
        assert!(!swap(&t, &s, &dir.join("save"), |_| unreachable!()).unwrap());
        assert_eq!(fs::read(&t).unwrap(), b"trial");
        fs::remove_dir_all(dir).unwrap();
    }
}
