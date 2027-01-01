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
// Keep the durable, independently created copy as the one-shot installer.
fn backup(target: &Path, old: &Path) -> io::Result<()> {
    let mut dst = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(old)?;
    let result = fs::File::open(target)
        .and_then(|mut source| io::copy(&mut source, &mut dst))
        .and_then(|_| dst.sync_all());
    drop(dst);
    if result.is_err() {
        let _ = fs::remove_file(old);
    }
    result
}
fn retry<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for delay in [50, 100, 200, 400, 800, 1000, 1000] {
        match op() {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33 | 1224)) => {
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
            result => return result,
        }
    }
    op()
}
fn swap(
    target: &Path,
    stage: &Path,
    old: &Path,
    trial: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), (bool, String)> {
    if !old.is_file() {
        return Err((true, "Резервная копия отсутствует".into()));
    }
    retry(|| fs::rename(stage, target)).map_err(|e| (true, format!("Замена файла · {e}")))?;
    if let Err(e) = trial(target) {
        // The helper is mapped from old. Restore via a fresh sibling, never move old.
        let restore = old.with_extension("restore");
        let rollback = backup(old, &restore).and_then(|_| retry(|| fs::rename(&restore, target)));
        return match rollback {
            Ok(()) => Err((true, format!("Пробный запуск · {e}"))),
            Err(r) => Err((
                false,
                format!("Пробный запуск · {e}. Ошибка восстановления · {r}"),
            )),
        };
    }
    Ok(())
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
    // The verifier is pinned by THIS recorder build. Never take its hash from
    // the same remote release as the candidate. The optional helper is not a
    // service and is absent from hot capture paths.
    struct Helper {
        path: PathBuf,
        guard: Option<fs::File>,
        temporary: bool,
    }
    impl Drop for Helper {
        fn drop(&mut self) {
            self.guard.take();
            if self.temporary {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
    fn helper(target: &Path) -> Result<Helper, String> {
        let sha = option_env!("FLASHBACK_VERIFIER_SHA256").unwrap_or("");
        let bytes = option_env!("FLASHBACK_VERIFIER_BYTES")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_default();
        if sha.len() != 64
            || !sha.bytes().all(|b| b.is_ascii_hexdigit())
            || !(65536..=12 * 1024 * 1024).contains(&bytes)
        {
            return Err(
                "Эта сборка не содержит ключевых данных проверки. Установите официальный выпуск."
                    .into(),
            );
        }
        let manifest = Download {
            tag: format!("v{VERSION}"),
            path: format!("/{REPO}/releases/download/v{VERSION}/FlashbackVerify.exe"),
            bytes,
            sha: sha.into(),
        };
        let path = target.with_file_name("FlashbackVerify.exe");
        if let Ok(guard) = lock(&path, &manifest) {
            return Ok(Helper {
                path,
                guard: Some(guard),
                temporary: false,
            });
        }
        let data = get(&manifest.path, bytes, true)?;
        if !matches(&data, &manifest) {
            return Err("Контрольная сумма модуля проверки неверна.".into());
        }
        let path = target.with_extension(format!("{}.verify.exe", std::process::id()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .share_mode(0)
            .write(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        let mut helper = Helper {
            path,
            guard: None,
            temporary: true,
        };
        let wrote = file.write_all(&data);
        drop(file);
        drop(data);
        wrote.map_err(|e| e.to_string())?;
        helper.guard = Some(lock(&helper.path, &manifest).map_err(|e| e.to_string())?);
        Ok(helper)
    }
    fn verify(stage: &Staged) -> Result<Vec<u8>, String> {
        let d = &stage.manifest;
        let json = get(
            &format!("/repos/{REPO}/attestations/sha256:{}", d.sha),
            2 * 1024 * 1024,
            false,
        )
        .map_err(|e| format!("Не удалось получить подтверждение сборки · {e}"))?;
        check_proof(stage, &json)?;
        Ok(json)
    }
    fn check_proof(stage: &Staged, json: &[u8]) -> Result<(), String> {
        let d = &stage.manifest;
        let checker = helper(&stage.target)?;
        let mut child = Command::new(&checker.path)
            .arg(&stage.path)
            .arg(&d.tag)
            .arg(&d.sha)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Не запущен модуль проверки · {e}"))?;
        let sent = child
            .stdin
            .take()
            .is_some_and(|mut p| p.write_all(json).is_ok());

        use std::os::windows::io::AsRawHandle;
        let finished =
            sent && unsafe { WaitForSingleObject(child.as_raw_handle(), 30000) == WAIT_OBJECT_0 };
        if !finished {
            let _ = child.kill();
        }
        if !child.wait().is_ok_and(|s| s.success()) || !finished {
            return Err("Подлинность релиза не подтверждена. Обновление отменено.".into());
        }
        Ok(())
    }
    pub struct Staged {
        target: PathBuf,
        path: PathBuf,
        guard: Option<fs::File>,
        manifest: Download,
        proof: Vec<u8>,
        handed_off: bool,
    }
    impl Drop for Staged {
        fn drop(&mut self) {
            if self.handed_off {
                return;
            }
            self.guard.take();
            let _ = fs::remove_file(&self.path);
        }
    }
    fn lock(path: &Path, d: &Download) -> io::Result<fs::File> {
        let mut file = OpenOptions::new().read(true).share_mode(1).open(path)?;
        if file.metadata()?.len() != d.bytes as u64 {
            return Err(io::Error::other("Неверный размер файла."));
        }
        let mut contents = Vec::with_capacity(d.bytes + 1);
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
            proof: vec![],
            handed_off: false,
        };
        let wrote = file.write_all(&data).and_then(|_| file.sync_all());
        drop(file);
        drop(data);
        wrote.map_err(|e| e.to_string())?;
        stage.guard = Some(lock(&stage.path, &stage.manifest).map_err(|e| e.to_string())?);
        stage.proof = verify(&stage)?;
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
    pub fn is_trial() -> bool {
        std::env::var(READY_PID).is_ok_and(|s| s.parse::<u32>().is_ok())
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
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    fn handle(h: HANDLE) -> io::Result<OwnedHandle> {
        if h.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedHandle::from_raw_handle(h) })
        }
    }
    fn create_event(name: &[u16]) -> io::Result<OwnedHandle> {
        unsafe {
            let evt = handle(CreateEventW(null(), 1, 0, name.as_ptr()))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                return Err(io::Error::from_raw_os_error(ERROR_ALREADY_EXISTS as i32));
            }
            Ok(evt)
        }
    }
    fn wait_ready(
        mut child: std::process::Child,
        evt: &OwnedHandle,
        ms: u32,
        trial: bool,
    ) -> io::Result<()> {
        let handles = [child.as_raw_handle(), evt.as_raw_handle()];
        let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
        let error = if result == WAIT_OBJECT_0 + 1 {
            if !trial || unsafe { WaitForSingleObject(handles[0], 2000) } == WAIT_TIMEOUT {
                return Ok(());
            }
            io::Error::other("Программа завершилась сразу после запуска")
        } else if result == WAIT_TIMEOUT {
            io::Error::other(if trial {
                "Нет подтверждения за 20 с. Проверьте трей, настройки, горячие клавиши и запуск буфера."
            } else {
                "Установщик не ответил за 60 с"
            })
        } else if result == WAIT_OBJECT_0 {
            io::Error::other(format!(
                "Процесс завершился до подтверждения · {}",
                child.wait()?
            ))
        } else {
            io::Error::last_os_error()
        };
        let _ = child.kill();
        let _ = child.wait();
        Err(error)
    }
    fn trial(target: &Path, d: &Download) -> io::Result<()> {
        let _guard = retry(|| lock(target, d))?;
        let id = std::process::id();
        let evt = create_event(&event(id))?;
        let child = retry(|| Command::new(target).env(READY_PID, id.to_string()).spawn())?;
        wait_ready(child, &evt, 20000, true)
    }
    fn log(msg: &str) {
        let dir = crate::config::app_dir();
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("update.log");
        if fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024) {
            let _ = fs::rename(&path, dir.join("update.previous.log"));
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let _ = writeln!(f, "{t} v{VERSION} [{}] {msg}", std::process::id());
        }
    }
    fn failure(target: &Path, restored: bool, msg: &str) {
        log(msg);
        let status = if restored {
            "Обновление отменено. Запускается прежняя версия."
        } else {
            "Установка прервана. Проверьте резервную копию *.previous.exe."
        };
        let text = format!("{status}\n{msg}\nЖурнал · %LOCALAPPDATA%\\Flashback\\update.log");
        unsafe {
            MessageBoxW(
                null_mut(),
                wide(&text).as_ptr(),
                wide("Flashback").as_ptr(),
                MB_ICONERROR,
            );
        }
        if restored {
            if let Err(e) = retry(|| {
                Command::new(target)
                    .env_remove(READY_PID)
                    .arg("--rollback")
                    .spawn()
            }) {
                log(&format!("Не удалось перезапустить прежнюю версию · {e}"));
            }
        }
    }
    const MODE: &str = "--flashback-install-v1";
    fn handoff_event(pid: u32) -> Vec<u16> {
        wide(&format!("Local\\Flashback.Install.{pid}"))
    }
    fn handoff(s: &Staged, old: &Path) -> io::Result<()> {
        let pid = std::process::id();
        let evt = create_event(&handoff_event(pid))?;
        // Hold both images against writes and deletion through CreateProcess.
        let guard = OpenOptions::new().read(true).share_mode(1).open(old)?;
        if fs::read(old)? != fs::read(&s.target)? {
            return Err(io::Error::other("Копия установщика не совпадает"));
        }
        let d = &s.manifest;
        let mut child = retry(|| {
            let mut command = Command::new(old);
            let args = [
                pid.to_string(),
                d.tag.clone(),
                d.bytes.to_string(),
                d.sha.clone(),
            ];
            #[cfg(not(test))]
            command.arg(MODE).args(args);
            #[cfg(test)]
            command
                .args([
                    "--exact",
                    "update::platform::signed_handoff_worker",
                    "--ignored",
                ])
                .env("FB_TEST_ARGS", args.join(" "));
            command.env_remove(READY_PID).stdin(Stdio::piped()).spawn()
        })?;
        drop(guard);
        if let Err(e) = child.stdin.take().unwrap().write_all(&s.proof) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        wait_ready(child, &evt, 60000, false)
    }
    pub fn install(mut s: Staged) {
        let pid = std::process::id();
        let old = s.target.with_extension(format!("{pid}.previous.exe"));
        log(&format!("Установка {} · резервная копия", s.manifest.tag));
        if let Err(e) = backup(&s.target, &old) {
            failure(&s.target, true, &format!("Создание резервной копии · {e}"));
            return;
        }
        match handoff(&s, &old) {
            Ok(()) => s.handed_off = true,
            Err(e) => {
                let _ = fs::remove_file(old);
                failure(&s.target, true, &format!("Запуск установщика · {e}"));
            }
        }
    }
    fn parent_image(pid: u32) -> io::Result<(OwnedHandle, PathBuf)> {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        unsafe {
            let parent = handle(OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            ))?;
            let mut buf = vec![0u16; 32768];
            let mut n = buf.len() as u32;
            if QueryFullProcessImageNameW(parent.as_raw_handle(), 0, buf.as_mut_ptr(), &mut n) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok((
                parent,
                PathBuf::from(OsString::from_wide(&buf[..n as usize])),
            ))
        }
    }
    fn worker(
        args: &[String],
        installed: &str,
        finish: impl FnOnce(&Staged, &Path),
    ) -> Result<(), Box<dyn std::error::Error>> {
        let [pid, tag, size, sha] = args else {
            return Err("Параметры установки".into());
        };
        let pid = pid.parse::<u32>()?;
        let bytes = size.parse::<usize>()?;
        if !(65536..=32 * 1024 * 1024).contains(&bytes)
            || sha.len() != 64
            || !sha.bytes().all(|b| b.is_ascii_hexdigit())
            || tag.strip_prefix('v').and_then(version) <= version(installed)
        {
            return Err("Недопустимый манифест".into());
        }
        let (parent, target) = parent_image(pid)?;
        let old = std::env::current_exe()?;
        if old != target.with_extension(format!("{pid}.previous.exe"))
            || fs::read(&old)? != fs::read(&target)?
        {
            return Err("Неверный родительский процесс".into());
        }
        let path = target.with_extension(format!("{pid}.pending.exe"));
        let manifest = Download {
            tag: tag.clone(),
            sha: sha.clone(),
            bytes,
            path: String::new(),
        };
        let guard = lock(&path, &manifest)?;
        let mut s = Staged {
            target,
            path,
            manifest,
            guard: Some(guard),
            proof: vec![],
            handed_off: true,
        };
        io::stdin()
            .take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut s.proof)?;
        if s.proof.len() > 2 * 1024 * 1024 {
            return Err("Размер подтверждения".into());
        }
        check_proof(&s, &s.proof)?;
        let evt =
            handle(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, handoff_event(pid).as_ptr()) })?;
        if unsafe { SetEvent(evt.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        s.handed_off = false;
        if unsafe { WaitForSingleObject(parent.as_raw_handle(), 30000) } != WAIT_OBJECT_0 {
            failure(
                &s.target,
                false,
                "Прежний процесс не завершился за 30 с. Файлы не заменены.",
            );
            return Ok(());
        }
        log("Прежний процесс завершён. Замена EXE");
        s.guard.take();
        finish(&s, &old);
        Ok(())
    }
    fn finish_install(s: &Staged, old: &Path) {
        match swap(&s.target, &s.path, old, |p| trial(p, &s.manifest)) {
            Ok(()) => log(&format!("Установлена {}", s.manifest.tag)),
            Err((ok, msg)) => failure(&s.target, ok, &msg),
        }
    }
    // The Windows CI fixture supplies the actual release and its public proof.
    #[test]
    #[ignore = "requires signed Windows release fixture"]
    fn signed_handoff_parent() {
        let target = std::env::current_exe().unwrap();
        let pid = std::process::id();
        let path = target.with_extension(format!("{pid}.pending.exe"));
        let old = target.with_extension(format!("{pid}.previous.exe"));
        fs::copy(target.with_file_name("candidate.exe"), &path).unwrap();
        let manifest = Download {
            tag: format!("v{VERSION}"),
            sha: std::env::var("FB_TEST_HASH").unwrap(),
            bytes: path.metadata().unwrap().len() as usize,
            path: String::new(),
        };
        let guard = lock(&path, &manifest).unwrap();
        let proof = fs::read(target.with_file_name("proof.json")).unwrap();
        let mut s = Staged {
            target,
            path,
            manifest,
            guard: Some(guard),
            proof,
            handed_off: false,
        };
        backup(&s.target, &old).unwrap();
        handoff(&s, &old).unwrap();
        s.handed_off = true;
    }
    #[test]
    #[ignore = "spawned by signed_handoff_parent"]
    fn signed_handoff_worker() {
        let args = std::env::var("FB_TEST_ARGS").unwrap();
        worker(
            &args
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            "0.7.2",
            |s, old| {
                let err = swap(&s.target, &s.path, old, |p| {
                    let _guard = lock(p, &s.manifest).unwrap();
                    Err(io::Error::other("simulated trial failure"))
                })
                .unwrap_err();
                assert!(err.0 && err.1.contains("simulated trial failure"));
                assert_eq!(fs::read(old).unwrap(), fs::read(&s.target).unwrap());
                fs::write(s.target.with_file_name("rollback.ok"), b"ok").unwrap();
            },
        )
        .unwrap();
    }
    pub fn run_installer() -> bool {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() != Some(std::ffi::OsStr::new(MODE)) {
            return false;
        }
        if let Err(e) = worker(
            &args
                .take(5)
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            VERSION,
            finish_install,
        ) {
            log(&format!("Подготовка установщика · {e}"));
            std::process::exit(1);
        }
        true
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
    fn bounded_retry_only_for_locks() {
        let mut count = 0;
        retry(|| {
            count += 1;
            if count == 1 {
                Err(io::Error::from_raw_os_error(32))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(count, 2);
        let mut count = 0;
        let result = retry(|| {
            count += 1;
            Err::<(), _>(io::Error::from_raw_os_error(112))
        });
        assert!(result.is_err());
        assert_eq!(count, 1);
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
        assert!(swap(&t, &s, &b, |_| unreachable!()).unwrap_err().0);
        backup(&t, &b).unwrap();
        assert!(backup(&t, &b).is_err());
        let err = swap(&t, &s, &b, |_| Err(io::Error::from_raw_os_error(5))).unwrap_err();
        assert!(err.0 && err.1.contains('5'));
        assert_eq!(fs::read(&t).unwrap(), b"good");
        assert!(!s.exists());
        assert!(swap(&t, &s, &b, |_| unreachable!()).unwrap_err().0);
        assert_eq!(fs::read(&t).unwrap(), b"good");
        fs::write(&s, "trial").unwrap();
        swap(&t, &s, &b, |_| Ok(())).unwrap();
        assert_eq!(fs::read(&b).unwrap(), b"good");
        assert_eq!(fs::read(&t).unwrap(), b"trial");
        fs::remove_dir_all(dir).unwrap();
    }
}
