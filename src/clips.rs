use crate::ring::HZ;
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tiny_skia::Pixmap;
pub struct Item {
    pub path: PathBuf,
    pub name: String,
    pub created: u64,
    pub date: String,
    pub size: u64,
    pub duration: u64,
    pub partial: bool,
    pub thumb: Option<Pixmap>,
}
pub const SORT: [&str; 4] = ["Сначала новые", "По имени", "По размеру", "По длительности"];
pub fn stamp(t: u64) -> String {
    let ticks = t.saturating_mul(1000) / HZ;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ticks / 3600000,
        ticks / 60000 % 60,
        ticks / 1000 % 60,
        ticks % 1000
    )
}
fn date(t: u64) -> String {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::{
            Foundation::FILETIME, Storage::FileSystem::FileTimeToLocalFileTime,
            System::Time::FileTimeToSystemTime,
        };
        let ft = (t + 11644473600) * 10000000;
        let mut local = std::mem::zeroed();
        let mut s = std::mem::zeroed();
        if FileTimeToLocalFileTime(
            &FILETIME {
                dwLowDateTime: ft as u32,
                dwHighDateTime: (ft >> 32) as u32,
            },
            &mut local,
        ) != 0
            && FileTimeToSystemTime(&local, &mut s) != 0
        {
            return format!(
                "{:02}.{:02}.{}   {:02}:{:02}",
                s.wDay, s.wMonth, s.wYear, s.wHour, s.wMinute
            );
        }
    }
    t.to_string()
}
// Limit recursion to the two components this recorder creates. Never follow
// a directory link/junction from the recording folder.
pub fn bucket(exe: Option<&str>) -> String {
    let Some(exe) = exe else {
        return "Экран".into();
    };
    let stem = exe
        .rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
        .map_or(exe, |(s, _)| s);
    let mut name: String = stem
        .chars()
        .take(64)
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    name.truncate(name.trim_end_matches([' ', '.']).len());
    if name.is_empty() {
        return "Окно".into();
    }
    let first = name.split('.').next().unwrap().trim().to_uppercase();
    if matches!(
        first.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (first.starts_with("COM") || first.starts_with("LPT")) && first.chars().count() == 4
    {
        name.insert(0, '_');
    }
    name
}
fn date_dir(s: &str) -> bool {
    s.len() == 10
        && s.bytes().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}
fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    m.is_symlink()
}
pub fn ensure_folder(dir: &Path) -> std::io::Result<()> {
    let day = dir
        .parent()
        .ok_or_else(|| std::io::Error::other("Проверьте путь папки."))?;
    for child in [day, dir] {
        fs::create_dir_all(child)?;
        if link(&fs::symlink_metadata(child)?) {
            return Err(std::io::Error::other(
                "Вместо папки записи обнаружена ссылка.",
            ));
        }
    }
    Ok(())
}
pub fn scan(path: &Path, stop: impl Fn() -> bool) -> Result<Vec<Item>, String> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let mut list = vec![];
    let mut dirs = vec![(path.to_owned(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(v) => v,
            Err(e) if depth == 0 => return Err(e.to_string()),
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if stop() {
                return Ok(list);
            }
            let file = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if depth < 2
                && (depth == 1 || date_dir(&name))
                && entry.file_type().is_ok_and(|t| t.is_dir())
            {
                if entry.metadata().is_ok_and(|m| !link(&m)) {
                    dirs.push((file, depth + 1));
                }
                continue;
            }
            if depth == 1 {
                continue;
            }
            let n = name.to_lowercase();
            let partial = n.ends_with(".mkv.partial") || n.ends_with(".fmp4.partial");
            if !(partial || n.ends_with(".mp4") || n.ends_with(".mkv")) {
                continue;
            }
            let Ok(m) = entry.metadata() else { continue };
            if !m.is_file() || link(&m) {
                continue;
            }
            let created = m
                .created()
                .or_else(|_| m.modified())
                .ok()
                .and_then(|d| d.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let duration = crate::remux::duration(&file).unwrap_or(0);
            let name = if depth == 2 {
                format!(
                    "{} · {name}",
                    dir.file_name().unwrap_or_default().to_string_lossy()
                )
            } else {
                name
            };
            list.push(Item {
                path: file,
                name,
                created,
                date: date(created),
                size: m.len(),
                duration,
                partial,
                thumb: None,
            });
        }
    }
    Ok(list)
}
#[derive(Default)]
pub struct Catalog {
    pub items: Vec<Item>,
    pub order: Vec<usize>,
    pub start: usize,
    pub sort: usize,
    pub query: String,
    pub loaded: bool,
    pub selected: usize,
    pub position: u64,
    pub a: u64,
    pub b: u64,
    pub playing: bool,
    pub player: bool,
}
impl Catalog {
    pub fn sort(&mut self) {
        let q = self.query.to_lowercase();
        self.order = (0..self.items.len())
            .filter(|&i| self.items[i].name.to_lowercase().contains(&q))
            .collect();
        self.order.sort_by(|&i, &j| {
            let a = &self.items[i];
            let b = &self.items[j];
            match self.sort {
                1 => a.name.cmp(&b.name),
                2 => b.size.cmp(&a.size),
                3 => b.duration.cmp(&a.duration),
                _ => b.created.cmp(&a.created).then_with(|| b.name.cmp(&a.name)),
            }
        });
        self.start = 0;
    }
    pub fn pages(&mut self, by: i32) {
        self.start = (self.start as i64 + by as i64 * 4)
            .clamp(0, (self.order.len().saturating_sub(1) / 4 * 4) as i64)
            as usize;
    }
    pub fn visible(&self) -> &[usize] {
        &self.order[self.start..(self.start + 4).min(self.order.len())]
    }
    pub fn current(&self) -> &Item {
        &self.items[self.selected]
    }
    pub fn select(&mut self, i: usize) {
        self.selected = i;
        self.position = 0;
        self.a = 0;
        self.b = self.current().duration;
        self.player = false;
        self.playing = false;
    }
}
pub fn new_name(path: &Path, s: &str) -> Result<PathBuf, String> {
    let s = s.trim();
    if s.is_empty()
        || s.contains(['\\', '/', ':', '?', '*', '"', '<', '>', '|'])
        || s.ends_with('.')
        || s.chars().any(|v| v.is_control())
    {
        return Err("Недопустимое имя.".into());
    }
    let dest = path.with_file_name(format!(
        "{}.{}",
        s,
        path.extension().unwrap_or_default().to_string_lossy()
    ));
    if dest.exists() {
        return Err("Такое имя уже занято.".into());
    }
    Ok(dest)
}
pub fn output(path: &Path, trim: bool) -> Result<PathBuf, String> {
    let base = path.file_stem().unwrap_or_default().to_string_lossy();
    let suffix = if trim {
        "cut"
    } else if path.extension().is_some_and(|e| e == "partial") {
        "rescued"
    } else {
        "remux"
    };
    for i in 1..=1000 {
        let name = path.with_file_name(format!("{base}_{suffix}_{i}.mp4"));
        if !name.exists() && !name.with_extension("part").exists() {
            return Ok(name);
        }
    }
    Err("Не удалось выбрать имя файла.".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn safe_names_and_bounded_gallery() {
        assert_eq!(bucket(Some("CON.exe")), "_CON");
        assert_eq!(bucket(Some("GTA5.EXE")), "GTA5");
        assert_eq!(bucket(Some("..")), "Окно");
        assert!(!bucket(Some("..\\evil.exe")).contains('\\'));
        let home = std::env::temp_dir().join(format!("fb-sort-{}", std::process::id()));
        let folder = home.join("2026-12-29").join("GTA5");
        ensure_folder(&folder).unwrap();
        fs::write(folder.join("Clip.mp4"), b"A").unwrap();
        fs::write(home.join("Rec.mkv"), b"A").unwrap();
        fs::create_dir_all(home.join("Unrelated")).unwrap();
        fs::write(home.join("Unrelated").join("Private.mp4"), b"A").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.join("Unrelated"), home.join("2026-12-29").join("Link"))
            .unwrap();
        let list = scan(&home, || false).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|i| i.name.starts_with("GTA5")));
        fs::remove_dir_all(home).unwrap()
    }
    #[test]
    fn files_and_paging() {
        let d = std::env::temp_dir().join(format!("flash-pages-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        for i in 0..9 {
            fs::write(d.join(format!("Clip{i}.mp4")), vec![1; i + 2]).unwrap();
        }
        fs::write(d.join("other.txt"), "x").unwrap();
        let mut c = Catalog {
            items: scan(&d, || false).unwrap(),
            sort: 2,
            ..Default::default()
        };
        c.sort();
        assert_eq!(c.order.len(), 9);
        assert_eq!(c.items[c.visible()[0]].size, 10);
        c.pages(2);
        assert_eq!(c.visible().len(), 1);
        c.query = "CLIP7".into();
        c.sort();
        assert_eq!(c.visible().len(), 1);
        let src = d.join("Clip7.mp4");
        assert!(new_name(&src, "../file").is_err());
        assert!(new_name(&src, "Clip6").is_err());
        assert_ne!(output(&src, true).unwrap(), src);
        fs::remove_dir_all(d).unwrap();
    }
}
