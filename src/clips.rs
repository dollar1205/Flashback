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
pub fn scan(path: &Path, stop: impl Fn() -> bool) -> Result<Vec<Item>, String> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let mut list = vec![];
    for entry in fs::read_dir(path).map_err(|e| e.to_string())?.flatten() {
        if stop() {
            break;
        }
        let file = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let n = name.to_lowercase();
        let partial = n.ends_with(".mkv.partial");
        if !(partial || n.ends_with(".mp4") || n.ends_with(".mkv")) {
            continue;
        }
        let Ok(m) = entry.metadata() else { continue };
        if !m.is_file() || m.is_symlink() {
            continue;
        }
        let created = m
            .created()
            .or_else(|_| m.modified())
            .ok()
            .and_then(|d| d.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let duration = crate::remux::duration(&file).unwrap_or(0);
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
