// A single on-demand, DPI-scaled surface. No event loop or graphics context is needed in the tray.
use crate::config::{Mode, Settings, ACTIONS};
use ab_glyph::{point, Font, FontArc, ScaleFont};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};
pub const W: i32 = 744;
pub const H: i32 = 566;
const BG: u32 = 0x101113;
const CARD: u32 = 0x1b1d20;
const EDGE: u32 = 0x303336;
const TXT: u32 = 0xf6f7f8;
const MUTED: u32 = 0xa3a7b0;
const GREEN: u32 = 0xb1f886;
const INK: u32 = 0x14200e;
const RED: u32 = 0xff7971;
const NOISE: [&str; 4] = ["Выкл.", "Мягкое", "Среднее", "Сильное"];
const TONE: [&str; 4] = ["Без коррекции", "Естественный", "Чёткий", "Яркий"];

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum ProbeState {
    #[default]
    Idle,
    Recording,
    Monitoring,
    Preparing,
    Ready(u16),
    Listening(bool),
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Field {
    Source,
    Size,
    Fps,
    Rate,
    Codec,
    Container,
    Preset,
    Gop,
    Encoder,
    Seconds,
    Limit,
    Sound(usize),
    Gain(usize),
    Noise,
    Tone,
    Dsp(u8),
    VoicePreset,
    Game,
    GameParam(u8),
    IdleMinutes,
    Search,
    Sort,
    Rename,
    Aac,
    Key(usize),
    QuickLength(usize),
    Adaptive(u8),
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Page(usize),
    Hide,
    Record,
    Arm,
    Clip,
    Quick(usize),
    Mute,
    RecordProbe,
    StopProbe,
    MonitorMic,
    Inspect(usize),
    BackGallery,
    BrowseBy(i32),
    DeleteClip,
    Reveal,
    Export(bool),
    SeekAt(u16),
    Mark(bool),
    Play,
    SaveProfile,
    DropProfile,
    Update(bool),
    Notes(i32),
    Listen(bool),
    Open,
    Browse,
    Edit(Field),
    Toggle(u8),
    Apply,
    Undo,
    Cancel,
    Choice(usize),
    Submit,
    Clear,
}
pub struct Dialog {
    pub field: Field,
    pub title: String,
    pub text: String,
    pub replace: bool,
    pub options: Vec<(String, String)>,
    pub selected: usize,
    pub first: usize,
}
impl Dialog {
    pub fn new(
        field: Field,
        title: &str,
        text: String,
        mut options: Vec<(String, String)>,
    ) -> Self {
        if matches!(field, Field::Fps | Field::GameParam(0))
            && !options.is_empty()
            && !options.iter().any(|(s, _)| *s == text)
        {
            if let Ok(value) = text.parse::<u32>() {
                options.push((text.clone(), fps_label(value)));
            }
        }
        let selected = options.iter().position(|(s, _)| *s == text).unwrap_or(0);
        Self {
            field,
            title: title.into(),
            text: if options.is_empty() {
                text
            } else {
                String::new()
            },
            replace: true,
            options,
            selected,
            first: selected.saturating_sub(4),
        }
    }
    pub fn custom_value(&self) -> Option<String> {
        if matches!(self.field, Field::Fps | Field::GameParam(0)) {
            let value = self.text.trim().parse::<u32>().ok()?;
            return (value == 0
                || (crate::cadence::MIN_FPS..=crate::cadence::MAX_FPS).contains(&value))
            .then(|| value.to_string());
        }
        if self.field != Field::Size {
            return None;
        }
        let v = self
            .text
            .to_lowercase()
            .replace(['х', '×'], "x")
            .replace(' ', "");
        let (w, h) = v.split_once('x')?;
        let (w, h) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
        Some(format!("{w}x{h}"))
    }
    pub fn matches(&self) -> Vec<usize> {
        let needle = self.text.to_lowercase();
        self.options
            .iter()
            .enumerate()
            .filter_map(|(i, (_, v))| {
                if v.to_lowercase().contains(&needle) {
                    Some(i)
                } else {
                    None
                }
            })
            .collect()
    }
    pub fn key(&self) -> bool {
        matches!(self.field, Field::Key(_))
    }
    pub fn move_by(&mut self, d: i32) {
        let end = self.matches().len().saturating_sub(1);
        self.selected = (self.selected as i32 + d).clamp(0, end as i32) as usize;
        self.first = self
            .first
            .min(self.selected)
            .max(self.selected.saturating_sub(7));
    }
    pub fn input(&mut self, c: char) {
        if self.key() {
            return;
        }
        if c == '\x08' {
            self.text.pop();
            self.replace = false
        } else if !c.is_control()
            && self.text.len() < 200
            && (!self.options.is_empty()
                || matches!(self.field, Field::Search | Field::Rename)
                || c.is_ascii_digit())
        {
            if self.replace {
                self.text.clear();
                self.replace = false
            }
            if !self.options.is_empty()
                || matches!(self.field, Field::Search | Field::Rename)
                || self.text.len() < 6
            {
                self.text.push(c)
            }
        } else {
            return;
        }
        self.selected = 0;
        self.first = 0;
    }
}
pub struct Panel {
    pub page: usize,
    pub diagnostics: crate::diagnostics::Display,
    pub surface: Option<Pixmap>,
    pub gallery: Option<Box<crate::clips::Catalog>>,
    pub probe: ProbeState,
    pub peak: u32,
    pub checking: bool,
    pub release: Option<std::sync::Arc<crate::update::Release>>,
    pub notes: usize,
    pub game: usize,
    pub paused: bool,
    pub session: Option<Box<Settings>>,
    pub draft: Settings,
    pub modal: Option<Dialog>,
    pub hover: Option<Action>,
    pub fonts: [FontArc; 2],
    pub hit: Vec<(Action, [i32; 4])>,
    pub labels: [String; 3],
    pub status: String,
    pub error: bool,
}
impl Panel {
    pub fn new(cfg: &Settings, fonts: [FontArc; 2]) -> Self {
        Self {
            page: 0,
            diagnostics: Default::default(),
            surface: None,
            gallery: None,
            probe: ProbeState::Idle,
            peak: 0,
            checking: false,
            release: None,
            notes: 0,
            game: 0,
            paused: false,
            session: None,
            draft: cfg.clone(),
            modal: None,
            hover: None,
            fonts,
            hit: vec![],
            labels: Default::default(),
            status: String::new(),
            error: false,
        }
    }
    pub fn at(&self, x: i32, y: i32) -> Option<Action> {
        self.hit
            .iter()
            .rev()
            .find(|(_, r)| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
            .map(|v| v.0)
    }
    pub fn focus(&mut self, dir: i32) {
        let n = self.hit.len();
        if n == 0 {
            return;
        }
        let at = self
            .hit
            .iter()
            .position(|p| Some(p.0) == self.hover)
            .map_or(if dir > 0 { 0 } else { n - 1 }, |i| {
                (i as i32 + dir).rem_euclid(n as i32) as usize
            });
        self.hover = Some(self.hit[at].0)
    }
    pub fn set(&mut self, field: Field, text: &str) -> Result<(), String> {
        use Field::*;
        let num = || text.parse::<u32>().map_err(|_| "Введите число.".to_owned());
        let c = &mut self.draft;
        match field {
            Search | Sort => {
                if let Some(g) = self.gallery.as_mut() {
                    if field == Search {
                        g.query = text.to_string();
                    } else {
                        g.sort = num()?.min(3) as usize;
                    }
                    g.sort();
                }
            }
            Rename => {}
            Source => c.source = text.into(),
            Size => {
                let (x, y) = text.split_once('x').ok_or("Неверный размер")?;
                c.width = x.parse().map_err(|_| "Ширина")?;
                c.height = y.parse().map_err(|_| "Высота")?
            }
            Fps => {
                let v = num()?;
                if v != 0 && !(crate::cadence::MIN_FPS..=crate::cadence::MAX_FPS).contains(&v) {
                    return Err("FPS: по монитору или 30–360.".into());
                }
                c.fps = v;
            }
            Adaptive(i) => {
                *match i {
                    0 => &mut c.adaptive.low,
                    1 => &mut c.adaptive.medium,
                    _ => &mut c.adaptive.threshold,
                } = num()?
            }
            Rate => c.kbps = num()?,
            Container => {
                c.mkv = text == "mkv";
                c.fragmented = text == "fmp4";
            }
            Encoder => c.encoder = num()?,
            Codec => {
                c.hevc = text == "hevc";
                c.av1 = text == "av1";
            }
            Preset => {
                c.preset = num()?;
                c.smart.auto_preset = false;
            }
            Gop => c.gop = num()?,
            Seconds => c.seconds = num()?,
            Limit => c.limit_mb = num()?,
            Sound(i) => {
                c.sound[i] = text.into();
                self.labels[i].clear();
            }
            Gain(i) => c.gain[i] = num()?,
            IdleMinutes => c.idle_minutes = num()?,
            Game => {
                self.game = if let Some(i) = c
                    .games
                    .iter()
                    .position(|g| g.exe.eq_ignore_ascii_case(text))
                {
                    i
                } else {
                    let new = crate::config::Game::preset(text.into(), c);
                    c.games.push(new);
                    c.games.len() - 1
                };
            }
            GameParam(i) => {
                let g = c.games.get_mut(self.game).ok_or("Выберите игру.")?;
                *match i {
                    0 => &mut g.fps,
                    1 => &mut g.kbps,
                    _ => &mut g.seconds,
                } = num()?;
            }
            VoicePreset => c.mic = crate::voice::VoiceSettings::preset(num()?),
            Dsp(i) => {
                let n = num()?;
                let mut v = c.mic;
                *match i {
                    0 => &mut v.gate_db,
                    1 => &mut v.threshold,
                    2 => &mut v.ratio,
                    3 => &mut v.attack,
                    4 => &mut v.release,
                    _ => &mut v.makeup,
                } = n;
                if !v.valid() {
                    return Err("Значение за пределами диапазона.".into());
                }
                c.mic = v;
            }
            Noise | Tone => {
                let level = num()?;
                if level > 3 {
                    return Err("Выберите один из вариантов.".into());
                }
                if field == Noise {
                    c.mic.noise = level as u8;
                } else {
                    c.mic.tone = level as u8;
                }
                if level > 0 {
                    c.mic.enabled = true;
                }
            }
            Aac => c.audio_kbps = num()?,
            QuickLength(i) => c.extra_seconds[i] = num()?,
            Key(i) if i >= 4 => c.extra_keys[i - 4] = text.into(),
            Key(i) => c.hotkeys[i] = text.into(),
        }
        Ok(())
    }
    pub fn dialog(&mut self, field: Field, options: Vec<(String, String)>) {
        use Field::*;
        let c = &self.draft;
        let (title, value) = match field {
            Search => (
                "Поиск записей",
                self.gallery
                    .as_ref()
                    .map(|g| g.query.clone())
                    .unwrap_or_default(),
            ),
            Sort => (
                "Сортировка",
                self.gallery
                    .as_ref()
                    .map(|g| g.sort.to_string())
                    .unwrap_or_default(),
            ),
            Rename => (
                "Новое имя без расширения",
                self.gallery
                    .as_ref()
                    .and_then(|g| g.current().path.file_stem())
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            ),
            Source => ("Экран или окно", c.source.clone()),
            Size => ("Размер видео", format!("{}x{}", c.width, c.height)),
            Adaptive(i) => match i {
                0 => ("Минимум буфера, 30–360 FPS", c.adaptive.low.to_string()),
                1 => (
                    "Средние изменения, 30–360 FPS",
                    c.adaptive.medium.to_string(),
                ),
                _ => ("Порог полного FPS, 1–30%", c.adaptive.threshold.to_string()),
            },
            Fps => ("Максимальный FPS", c.fps.to_string()),
            Rate => ("Битрейт, 1000–100000 кбит/с", c.kbps.to_string()),
            Container => (
                "Контейнер записи и клипов",
                if c.mkv {
                    "mkv"
                } else if c.fragmented {
                    "fmp4"
                } else {
                    "mp4"
                }
                .into(),
            ),
            Encoder => ("Аппаратный кодировщик", c.encoder.to_string()),
            Codec => (
                "Кодек видео",
                if c.av1 {
                    "av1"
                } else if c.hevc {
                    "hevc"
                } else {
                    "avc"
                }
                .into(),
            ),
            Preset => ("Скорость кодировщика", c.preset.to_string()),
            Gop => ("Интервал ключевых кадров, 1–5 с", c.gop.to_string()),
            Seconds => ("Длина клипа, 5–600 с", c.seconds.to_string()),
            Limit => ("Лимит буфера, 8–4096 МБ", c.limit_mb.to_string()),
            Sound(i) => (
                [
                    "Системный звук или приложение",
                    "Дополнительное приложение",
                    "Микрофон",
                ][i],
                c.sound[i].clone(),
            ),
            Gain(i) => ("Громкость в записи, 0–200%", c.gain[i].to_string()),
            IdleMinutes => (
                "Пауза после 1–240 минут простоя",
                c.idle_minutes.to_string(),
            ),
            Game => (
                "Добавить игру или выбрать профиль",
                c.games
                    .get(self.game)
                    .map(|g| g.exe.clone())
                    .unwrap_or_default(),
            ),
            GameParam(i) => {
                let Some(g) = c.games.get(self.game) else {
                    return;
                };
                (
                    [
                        "Максимальный FPS",
                        "Битрейт, 1000–100000 кбит/с",
                        "Клип, 5–600 секунд",
                    ][i as usize],
                    [g.fps, g.kbps, g.seconds][i as usize].to_string(),
                )
            }
            VoicePreset => (
                "Пресет голоса",
                (0..5)
                    .find(|&i| crate::voice::VoiceSettings::preset(i) == c.mic)
                    .unwrap_or(0)
                    .to_string(),
            ),
            Dsp(i) => (
                [
                    "Порог гейта, 10–80 дБ ниже нуля",
                    "Threshold, 1–60 дБ ниже нуля",
                    "Ratio × 10, от 10 до 200 (30 = 3 к 1)",
                    "Attack, 1–200 мс",
                    "Release, 10–2000 мс",
                    "Makeup Gain, 0–24 дБ",
                ][i as usize],
                [
                    c.mic.gate_db,
                    c.mic.threshold,
                    c.mic.ratio,
                    c.mic.attack,
                    c.mic.release,
                    c.mic.makeup,
                ][i as usize]
                    .to_string(),
            ),
            Noise => ("Шумоподавление", c.mic.noise.to_string()),
            Tone => ("Тембр голоса", c.mic.tone.to_string()),
            Aac => ("Битрейт AAC на дорожку", c.audio_kbps.to_string()),
            QuickLength(i) => (
                "Длительность быстрого клипа, 5–600 с",
                c.extra_seconds[i].to_string(),
            ),
            Key(i) => (ACTIONS[i], c.keys().nth(i).unwrap().clone()),
        };
        self.modal = Some(Dialog::new(field, title, value, options));
        self.hover = None
    }
}
pub fn preselect(field: Field) -> Vec<(String, String)> {
    use Field::*;
    match field {
        Fps | GameParam(0) => {
            let mut list = vec![("0".into(), "По монитору · автоматически".into())];
            list.extend(
                [30, 45, 60, 75, 90, 120, 144, 165, 180, 240, 360]
                    .into_iter()
                    .map(|fps| (fps.to_string(), format!("{fps} FPS"))),
            );
            list
        }
        Sort => crate::clips::SORT
            .iter()
            .enumerate()
            .map(|(i, s)| (i.to_string(), s.to_string()))
            .collect(),
        Size => [
            (0, 0),
            (854, 480),
            (1280, 720),
            (1600, 900),
            (1920, 1080),
            (1920, 1200),
            (2560, 1080),
            (2560, 1440),
            (3440, 1440),
            (3840, 2160),
        ]
        .into_iter()
        .map(|(x, y)| {
            (
                format!("{x}x{y}"),
                if x == 0 {
                    "Как у источника".into()
                } else {
                    format!("{x} × {y}")
                },
            )
        })
        .collect(),
        VoicePreset => (0..5)
            .map(|i| {
                (
                    i.to_string(),
                    crate::voice::VoiceSettings::preset(i).name().into(),
                )
            })
            .collect(),
        Container => vec![
            (
                "fmp4".into(),
                "fMP4   ·   восстановление записи, клипы MP4".into(),
            ),
            ("mp4".into(), "MP4   ·   совместимость".into()),
            ("mkv".into(), "MKV   ·   восстановление после сбоя".into()),
        ],
        Codec => vec![
            ("avc".into(), "H.264  ·  совместимость".into()),
            ("hevc".into(), "H.265  ·  HEVC".into()),
            ("av1".into(), "AV1  ·  при поддержке GPU".into()),
        ],
        Preset => (1..=7)
            .map(|i| {
                (
                    i.to_string(),
                    format!(
                        "P{i}    {}",
                        match i {
                            1 => "Максимальная скорость",
                            2 => "Быстро",
                            3 => "Скорость",
                            4 => "Баланс",
                            5 => "Качество",
                            6 => "Высокое качество",
                            _ => "Максимальное качество",
                        }
                    ),
                )
            })
            .collect(),
        Noise | Tone => {
            let (names, tips) = if field == Noise {
                (
                    NOISE,
                    [
                        "исходный фон",
                        "для тихой комнаты",
                        "для работы за ПК",
                        "для заметного шума",
                    ],
                )
            } else {
                (
                    TONE,
                    [
                        "исходный тембр",
                        "лёгкая коррекция",
                        "меньше гулкости",
                        "акцент на разборчивости",
                    ],
                )
            };
            names
                .iter()
                .zip(tips)
                .enumerate()
                .map(|(i, (name, tip))| (i.to_string(), format!("{name}   ·   {tip}")))
                .collect()
        }
        Aac => [96, 128, 160, 192]
            .into_iter()
            .map(|v| (v.to_string(), format!("{v} кбит/с")))
            .collect(),
        _ => vec![],
    }
}
fn col(rgb: u32) -> Color {
    Color::from_rgba8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255)
}
struct Canvas<'a> {
    p: Pixmap,
    s: f32,
    ui: &'a mut Panel,
}
#[allow(clippy::too_many_arguments)]
impl Canvas<'_> {
    fn path(&mut self, p: PathBuilder, color: u32, stroke: f32) {
        let mut paint = Paint::default();
        paint.set_color(col(color));
        let Some(path) = p.finish() else { return };
        let tr = Transform::from_scale(self.s, self.s);
        if stroke == 0. {
            self.p.fill_path(&path, &paint, FillRule::Winding, tr, None)
        } else {
            let st = Stroke {
                width: stroke,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            self.p.stroke_path(&path, &paint, &st, tr, None)
        }
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u32) {
        let (x, y, w, h, r) = (x as f32, y as f32, w as f32, h as f32, r as f32);
        let mut b = PathBuilder::new();
        b.move_to(x + r, y);
        b.line_to(x + w - r, y);
        b.quad_to(x + w, y, x + w, y + r);
        b.line_to(x + w, y + h - r);
        b.quad_to(x + w, y + h, x + w - r, y + h);
        b.line_to(x + r, y + h);
        b.quad_to(x, y + h, x, y + h - r);
        b.line_to(x, y + r);
        b.quad_to(x, y, x + r, y);
        b.close();
        self.path(b, c, 0.)
    }
    fn circle(&mut self, x: i32, y: i32, r: i32, c: u32) {
        let mut p = PathBuilder::new();
        p.push_circle(x as f32, y as f32, r as f32);
        self.path(p, c, 0.)
    }
    fn line(&mut self, pts: &[(i32, i32)], thick: f32, c: u32) {
        let mut b = PathBuilder::new();
        b.move_to(pts[0].0 as f32, pts[0].1 as f32);
        for p in &pts[1..] {
            b.line_to(p.0 as f32, p.1 as f32)
        }
        self.path(b, c, thick)
    }
    fn text(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        size: i32,
        bold: bool,
        c: u32,
        t: &str,
        center: bool,
    ) {
        let f = &self.ui.fonts[bold as usize];
        let scale = size as f32 * self.s * f.height_unscaled() / f.units_per_em().unwrap_or(2048.);
        let font = f.as_scaled(scale);
        let mut off = 0.;
        let mut glyphs = Vec::new();
        let ell = font.glyph_id('…');
        for ch in t.chars() {
            let id = font.glyph_id(ch);
            let w = font.h_advance(id);
            if off + w > width as f32 * self.s {
                while glyphs
                    .last()
                    .is_some_and(|&(_, a)| a + font.h_advance(ell) * 1.7 > width as f32 * self.s)
                {
                    glyphs.pop();
                }
                if let Some((i, o)) = glyphs.last() {
                    off = o + font.h_advance(*i);
                }
                glyphs.push((ell, off));
                off += font.h_advance(ell);
                break;
            }
            glyphs.push((id, off));
            off += w;
        }
        let origin = x as f32 * self.s
            + if center {
                (width as f32 * self.s - off) / 2.
            } else {
                0.
            };
        let base = (y as f32 * self.s + (font.ascent() + font.descent()) / 2.).round();
        let w = self.p.width() as i32;
        let h = self.p.height() as i32;
        let pix = self.p.data_mut();
        for (id, a) in glyphs {
            let Some(g) =
                font.outline_glyph(id.with_scale_and_position(scale, point(origin + a, base)))
            else {
                continue;
            };
            let d = g.px_bounds().min;
            g.draw(|xx, yy, alpha| {
                let x = d.x as i32 + xx as i32;
                let y = d.y as i32 + yy as i32;
                if x < 0 || y < 0 || x >= w || y >= h {
                    return;
                }
                let pos = 4 * (x + y * w) as usize;
                for (i, channel) in [(c >> 16) as u8, (c >> 8) as u8, c as u8]
                    .iter()
                    .enumerate()
                {
                    let val = &mut pix[pos + i];
                    *val = (*val as f32 * (1. - alpha) + *channel as f32 * alpha) as u8;
                }
            })
        }
    }
    fn txt(&mut self, x: i32, y: i32, w: i32, size: i32, bold: bool, c: u32, t: &str) {
        self.text(x, y, w, size, bold, c, t, false)
    }
    fn hit(&mut self, a: Action, x: i32, y: i32, w: i32, h: i32) -> bool {
        self.ui.hit.push((a, [x, y, w, h]));
        self.ui.hover == Some(a)
    }
    fn button(&mut self, a: Action, x: i32, y: i32, w: i32, h: i32, s: &str, style: u8) {
        let hot = self.hit(a, x, y, w, h);
        let (fill, fg) = match style {
            1 => (if hot { 0xcaffaa } else { GREEN }, INK),
            2 => (if hot { 0x633535 } else { 0x442929 }, RED),
            3 => (if hot { 0x303937 } else { 0x26352d }, GREEN),
            _ => (if hot { 0x40444a } else { 0x2a2d31 }, TXT),
        };
        self.rect(x, y, w, h, 10, fill);
        self.text(x + 6, y + h / 2, w - 12, 14, true, fg, s, true)
    }
    fn field(&mut self, f: Field, x: i32, y: i32, w: i32, title: &str, value: &str) {
        self.txt(x, y + 8, w, 13, false, MUTED, title);
        let hot = self.hit(Action::Edit(f), x, y + 23, w, 39);
        self.rect(x, y + 23, w, 39, 9, if hot { GREEN } else { EDGE });
        self.rect(
            x + 1,
            y + 24,
            w - 2,
            37,
            8,
            if hot { 0x252b29 } else { 0x1b1d20 },
        );
        self.txt(x + 13, y + 42, w - 46, 14, true, TXT, value);
        self.line(
            &[
                (x + w - 24, y + 40),
                (x + w - 20, y + 44),
                (x + w - 16, y + 40),
            ],
            1.6,
            if hot { GREEN } else { MUTED },
        );
    }
    fn toggle(&mut self, id: u8, x: i32, y: i32, w: i32, title: &str, on: bool) {
        let hot = if self.ui.page == 5 {
            self.hit(Action::Toggle(id), x, y + 2, w, 30)
        } else {
            self.hit(Action::Toggle(id), x, y, w, 34)
        };
        self.txt(
            x,
            y + 17,
            w - 55,
            14,
            true,
            if hot { GREEN } else { TXT },
            title,
        );
        self.rect(
            x + w - 41,
            y + 6,
            41,
            22,
            11,
            if on { GREEN } else { 0x45494e },
        );
        self.circle(
            x + w - if on { 11 } else { 30 },
            y + 17,
            8,
            if on { INK } else { TXT },
        );
    }
    fn panel(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.rect(x, y, w, h, 15, 0x292b2f);
        self.rect(x + 1, y + 1, w - 2, h - 2, 14, CARD)
    }
    fn header(&mut self, m: Mode) {
        self.rect(26, 19, 31, 31, 9, GREEN);
        self.line(&[(34, 34), (41, 29), (41, 39), (34, 34)], 2.5, INK);
        self.line(&[(47, 29), (47, 39)], 2.6, INK);
        self.txt(68, 34, 210, 21, true, TXT, "Flashback");
        let (status, color) = if matches!(
            self.ui.probe,
            ProbeState::Recording | ProbeState::Monitoring
        ) {
            ("Проба голоса", RED)
        } else if self.ui.paused {
            ("Пауза буфера", MUTED)
        } else if m.busy {
            ("Подключение", MUTED)
        } else if m.record && m.buffer {
            ("Запись и буфер", RED)
        } else if m.record {
            ("Идёт запись", RED)
        } else if m.buffer {
            ("Буфер включён", GREEN)
        } else {
            ("Ожидание", MUTED)
        };
        self.button(
            Action::Page(9),
            302,
            17,
            145,
            35,
            "Галерея",
            if matches!(self.ui.page, 9 | 10) { 3 } else { 0 },
        );
        self.circle(498, 35, 4, color);
        self.txt(510, 35, 150, 13, true, color, status);
        let x = 680;
        let hot = self.hit(Action::Hide, x, 17, 38, 35);
        if hot {
            self.rect(x, 17, 38, 35, 10, EDGE)
        }
        self.line(&[(693, 29), (705, 41)], 1.7, TXT);
        self.line(&[(705, 29), (693, 41)], 1.7, TXT);
        self.rect(0, 106, W, 1, 0, 0x292a2d);
        for (i, (x, w, t)) in [
            (18, 111, "Главная"),
            (137, 95, "Видео"),
            (240, 90, "Звук"),
            (338, 137, "Микрофон"),
            (483, 121, "Клавиши"),
            (612, 114, "Общие"),
        ]
        .into_iter()
        .enumerate()
        {
            let hot = self.hit(Action::Page(i), x, 62, w, 44);
            let on = i == 5 && matches!(self.ui.page, 7 | 8 | 11 | 12 | 13)
                || i == self.ui.page
                || i == 3 && self.ui.page == 6;
            if hot && !on {
                self.rect(x, 65, w, 35, 8, CARD)
            }
            self.text(
                x,
                83,
                w,
                15,
                true,
                if on {
                    GREEN
                } else if hot {
                    TXT
                } else {
                    MUTED
                },
                t,
                true,
            );
            if on {
                self.rect(x + 12, 104, w - 24, 3, 1, GREEN)
            }
        }
    }
}
fn src_label(c: &Settings) -> String {
    if c.source == "primary" {
        "Основной монитор".into()
    } else if let Some(w) = c.source.strip_prefix("win:") {
        w.replace('|', "  ·  ")
    } else {
        format!("Монитор {}", c.source.trim_start_matches(r"\\.\DISPLAY"))
    }
}
fn dims(c: &Settings) -> String {
    if c.width == 0 {
        "Как у источника".into()
    } else {
        format!("{} × {}", c.width, c.height)
    }
}
fn codec(c: &Settings) -> &'static str {
    if c.av1 {
        "AV1"
    } else if c.hevc {
        "H.265"
    } else {
        "H.264"
    }
}
fn fps_label(fps: u32) -> String {
    if fps == 0 {
        "По монитору".into()
    } else {
        format!("{fps} FPS")
    }
}
fn keyname(s: &str) -> String {
    if s.is_empty() {
        "Не назначено".into()
    } else {
        s.replace('+', " + ")
    }
}
impl Canvas<'_> {
    fn main_page(&mut self, c: &Settings, m: Mode, bytes: usize) {
        use Action::*;
        self.panel(26, 130, 340, 210);
        self.panel(378, 130, 340, 210);
        self.circle(57, 164, 10, if m.record { RED } else { 0x613538 });
        self.circle(57, 164, 5, RED);
        self.txt(78, 164, 230, 17, true, TXT, "Запись экрана");
        self.txt(47, 205, 294, 15, false, TXT, &src_label(c));
        self.txt(
            47,
            232,
            297,
            13,
            false,
            MUTED,
            &format!("{}   ·   {}   ·   {}", dims(c), fps_label(c.fps), codec(c)),
        );
        self.button(
            Record,
            47,
            274,
            298,
            44,
            if m.record {
                "Остановить запись"
            } else {
                "Начать запись"
            },
            if m.record { 2 } else { 1 },
        );
        self.line(&[(400, 165), (405, 159), (410, 165)], 1.8, GREEN);
        self.line(
            &[
                (405, 160),
                (405, 168),
                (411, 173),
                (418, 171),
                (421, 165),
                (418, 159),
                (412, 156),
            ],
            1.8,
            GREEN,
        );
        self.txt(431, 164, 240, 17, true, TXT, "Быстрые клипы");
        self.txt(
            399,
            204,
            291,
            15,
            false,
            TXT,
            &format!("Последние {} с", c.seconds),
        );
        let hint = if m.buffer {
            format!(
                "{:.1} МБ  /  {} МБ в буфере",
                bytes as f32 / 1_000_000.,
                c.limit_mb
            )
        } else {
            format!("Клавиши   ·   {}", keyname(&c.hotkeys[0]))
        };
        self.txt(399, 232, 295, 13, false, MUTED, &hint);
        if m.buffer {
            self.button(Clip, 399, 274, 171, 44, "Сохранить клип", 1);
            self.button(Arm, 578, 274, 119, 44, "Выключить", 0)
        } else {
            self.button(Arm, 399, 274, 298, 44, "Включить буфер", 3)
        }
        self.panel(26, 354, 692, 120);
        self.txt(47, 384, 165, 14, true, TXT, "Папка видео");
        self.txt(
            191,
            384,
            376,
            13,
            false,
            MUTED,
            &c.folder.display().to_string(),
        );
        self.button(Open, 594, 366, 103, 35, "Открыть", 0);
        self.rect(47, 412, 650, 1, 0, EDGE);
        self.txt(47, 443, 145, 14, true, TXT, "Микрофон");
        let mic = c.sound[2] != "off";
        self.txt(
            191,
            443,
            390,
            13,
            false,
            MUTED,
            if !mic {
                "Не выбран"
            } else if m.muted {
                "Заглушён в записи"
            } else if m.active() {
                "В записи"
            } else {
                "Подключится при записи"
            },
        );
        if mic && m.active() {
            self.button(
                Mute,
                559,
                426,
                138,
                34,
                if m.muted {
                    "Включить"
                } else {
                    "Заглушить"
                },
                0,
            )
        } else {
            self.button(Page(3), 559, 426, 138, 34, "Настроить", 0)
        }
    }
    fn video(&mut self, c: &Settings) {
        use Field::*;
        self.field(
            Container,
            578,
            128,
            140,
            "Формат",
            if c.mkv {
                "MKV"
            } else if c.fragmented {
                "fMP4"
            } else {
                "MP4"
            },
        );
        self.field(Source, 26, 128, 323, "Источник видео", &src_label(c));
        self.field(Size, 365, 128, 197, "Разрешение", &dims(c));
        self.field(Codec, 26, 208, 201, "Кодек", codec(c));
        self.field(Fps, 243, 208, 144, "Макс. FPS", &fps_label(c.fps));
        self.field(
            Rate,
            403,
            208,
            168,
            if c.smart.vbr {
                "Битрейт · пик"
            } else {
                "Битрейт CBR"
            },
            &format!("{} кбит/с", c.kbps),
        );
        let preset = if c.smart.auto_preset {
            "Авто".into()
        } else {
            format!("P{}", c.preset)
        };
        self.field(Preset, 587, 208, 131, "Пресет", &preset);
        self.field(
            Seconds,
            26,
            288,
            215,
            "Длина клипа",
            &format!("{} с", c.seconds),
        );
        self.field(
            Limit,
            257,
            288,
            224,
            "Лимит буфера",
            &format!("{} МБ", c.limit_mb),
        );
        self.field(
            Gop,
            497,
            288,
            221,
            "Ключевой кадр каждые",
            &format!("{} с", c.gop),
        );
        self.toggle(0, 26, 371, 320, "Показывать курсор в записи", c.cursor);
        if c.source.starts_with("win:") {
            self.txt(
                378,
                388,
                340,
                13,
                false,
                MUTED,
                "Захват окна через Windows Graphics Capture",
            );
        } else {
            self.toggle(5, 378, 371, 340, "Монитор без рамки (DXGI)", c.monitor_dxgi);
        }
        self.field(
            Encoder,
            26,
            412,
            205,
            "Кодировщик",
            crate::config::gpu(c.encoder),
        );
        let mb = c.payload_mb();
        let low = mb * 1.05 > c.limit_mb as f32;
        self.rect(247, 432, 471, 42, 10, if low { 0x402823 } else { 0x1b2820 });
        let s = if low {
            format!("Для клипа нужно {mb:.0} МБ. Увеличьте лимит.")
        } else if c.mkv {
            format!("≈ {mb:.1} МБ · начало MKV по ключевому кадру")
        } else {
            format!("Около {mb:.1} МБ сжатых данных на клип.")
        };
        self.txt(
            258,
            452,
            449,
            13,
            true,
            if low { 0xffb48c } else { GREEN },
            &s,
        );
    }
    fn sound_name(&self, c: &Settings, i: usize) -> String {
        let k = c.sound[i].as_str();
        match k {
            "off" => "Выкл.".into(),
            "default" => "Устройство по умолчанию".into(),
            "video" => "Только выбранное окно или игра".into(),
            _ if k.starts_with("exe:") => format!("Только {}", &k[4..]),
            _ if k.starts_with("except:") => format!("Всё, кроме {}", &k[7..]),
            _ => {
                if self.ui.labels[i].is_empty() {
                    "Выбранное устройство".into()
                } else {
                    self.ui.labels[i].clone()
                }
            }
        }
    }
    fn audio(&mut self, c: &Settings) {
        use Field::*;
        for i in 0..3 {
            let v = self.sound_name(c, i);
            self.field(
                Sound(i),
                26,
                128 + 79 * i as i32,
                501,
                [
                    "Звук компьютера или приложения",
                    "Второе приложение",
                    "Микрофон",
                ][i],
                &v,
            );
            self.field(
                Gain(i),
                543,
                128 + 79 * i as i32,
                175,
                "Громкость",
                &format!("{} %", c.gain[i]),
            );
        }
        self.field(
            Aac,
            26,
            370,
            213,
            "Качество звука",
            &format!("{} кбит/с", c.audio_kbps),
        );
        self.toggle(1, 261, 367, 457, "Раздельные дорожки", c.separate);
        if c.separate {
            self.toggle(
                18,
                261,
                409,
                457,
                "Убрать общую дорожку микса",
                c.tracks_only,
            );
        } else {
            self.txt(
                261,
                425,
                455,
                13,
                false,
                MUTED,
                "Все включённые источники звучат в одном миксе.",
            );
        }
        let note = if c.tracks() == 0 {
            "Звук отключён".to_owned()
        } else if c.separate {
            format!(
                "AAC × {}    /    {}",
                c.tracks(),
                (0..3)
                    .filter(|&i| c.sound[i] != "off")
                    .map(|i| c.track_name(i))
                    .fold(
                        if c.mix_track() {
                            "Микс".to_string()
                        } else {
                            String::new()
                        },
                        |a, t| if a.is_empty() {
                            t
                        } else {
                            format!("{a}   +   {t}")
                        }
                    )
            )
        } else {
            "Для записи игры без системного звука выберите её окно или процесс в первой строке."
                .to_owned()
        };
        self.txt(
            26,
            465,
            692,
            13,
            false,
            if c.separate { GREEN } else { MUTED },
            &note,
        );
    }
    fn dynamics(&mut self, c: &Settings) {
        let v = c.mic;
        self.field(Field::VoicePreset, 26, 124, 332, "Пресет голоса", v.name());
        self.button(Action::Page(3), 511, 147, 207, 39, "К микрофону", 0);
        self.toggle(9, 26, 201, 314, "Шумовой гейт", v.enabled && v.gate);
        self.toggle(10, 380, 201, 338, "Компрессор", v.enabled && v.compressor);
        let fields = [
            ("Порог гейта", format!("−{} дБ", v.gate_db)),
            ("Threshold", format!("−{} дБ", v.threshold)),
            ("Ratio", format!("{:.1} : 1", v.ratio as f32 * 0.1)),
            ("Attack", format!("{} мс", v.attack)),
            ("Release", format!("{} мс", v.release)),
            ("Makeup Gain", format!("+{} дБ", v.makeup)),
        ];
        for (i, (label, value)) in fields.iter().enumerate() {
            self.field(
                Field::Dsp(i as u8),
                26 + (i % 3) as i32 * 236,
                251 + (i / 3) as i32 * 80,
                220,
                label,
                value,
            );
        }
        self.txt(
            26,
            426,
            690,
            13,
            false,
            MUTED,
            "Гейт приглушает фон в паузах. Компрессор выравнивает громкость речи.",
        );
        self.txt(
            26,
            453,
            690,
            13,
            false,
            MUTED,
            "Пороги задаются без знака минус. Большее число означает более низкий порог.",
        );
    }
    fn microphone(&mut self, c: &Settings, m: Mode) {
        use Action::*;
        use ProbeState::*;
        let cfg = c.mic;
        let device = self.sound_name(c, 2);
        self.field(Field::Sound(2), 26, 128, 501, "Устройство ввода", &device);
        self.field(
            Field::Gain(2),
            543,
            128,
            175,
            "Громкость",
            &format!("{} %", c.gain[2]),
        );
        self.field(
            Field::Noise,
            26,
            207,
            338,
            "Шумоподавление  ·  RNNoise",
            NOISE[cfg.noise as usize],
        );
        self.field(
            Field::Tone,
            380,
            207,
            338,
            "Тембр голоса",
            TONE[cfg.tone as usize],
        );
        self.toggle(6, 26, 289, 181, "Обработка", cfg.enabled);
        self.toggle(
            7,
            241,
            289,
            222,
            "Срез гула до 80 Гц",
            cfg.low_cut && cfg.enabled,
        );
        self.toggle(
            8,
            496,
            289,
            222,
            "Смягчение пиков",
            cfg.limiter && cfg.enabled,
        );
        self.panel(26, 341, 692, 134);
        self.txt(46, 367, 140, 15, true, TXT, "Проба голоса");
        self.button(Page(6), 479, 350, 218, 32, "Пресеты и динамика", 3);
        let level = (1. + (self.ui.peak.max(1) as f32 / 32768.).log10() / 3.).clamp(0., 1.);
        if self.ui.peak != 0 || !matches!(self.ui.probe, ProbeState::Ready(_)) {
            self.rect(192, 362, 175, 8, 4, EDGE);
        }
        if level > 0.02 {
            self.rect(
                192,
                362,
                (175. * level) as i32,
                8,
                4,
                if level > 0.957 { RED } else { GREEN },
            );
        }
        if self.ui.peak > 0 {
            self.txt(
                375,
                366,
                102,
                12,
                true,
                TXT,
                &format!("{:.0} дБ", 60. * (level - 1.)),
            );
        }
        let state = self.ui.probe;
        if m.active() {
            self.txt(
                46,
                397,
                650,
                14,
                false,
                MUTED,
                "Для пробы остановите буфер и запись на вкладке «Главная».",
            );
            self.txt(
                46,
                437,
                650,
                13,
                false,
                GREEN,
                "Громкость и фильтры можно менять во время записи кнопкой «Применить».",
            );
            return;
        }
        if c.sound[2] == "off" {
            self.txt(
                46,
                395,
                650,
                14,
                false,
                MUTED,
                "Выберите микрофон, чтобы записать фразу и сравнить звук до и после.",
            );
            self.button(
                Edit(Field::Sound(2)),
                46,
                418,
                215,
                38,
                "Выбрать микрофон",
                1,
            );
            return;
        }
        let msg = match state {
            Idle => "Скажите пару слов и сделайте паузу. Проба останется только в памяти.",
            Monitoring => {
                "Прослушивание в реальном времени. Используйте наушники во избежание эха."
            }
            Recording => "Говорите обычным голосом. Оставьте секунду тишины в конце.",
            Preparing => "Готовим звук для прослушивания…",
            Listening(false) => "Сейчас звучит оригинал без фильтров.",
            Listening(true) => "Сейчас звучит проба с выбранными настройками.",
            Ready(0) => "Сигнала нет. Проверьте выбор устройства и кнопку отключения микрофона.",
            Ready(32760..) => "Вход перегружен. Уменьшите усиление на микрофоне или в Windows.",
            Ready(_) if !cfg.enabled => {
                "Обработка выключена. Включите её, чтобы сравнить звук с оригиналом."
            }
            Ready(_) => "Меняйте настройки и слушайте ту же фразу до и после обработки.",
        };
        self.txt(46, 395, 651, 14, false, MUTED, msg);
        match state {
            Recording | Monitoring | Preparing | Listening(_) => {
                if state == Recording {
                    self.circle(162, 367, 4, RED);
                }
                self.button(
                    StopProbe,
                    46,
                    418,
                    185,
                    38,
                    if state == Recording {
                        "Отменить пробу"
                    } else {
                        "Остановить"
                    },
                    2,
                );
                if let Listening(processed) = state {
                    self.button(
                        Listen(!processed),
                        243,
                        418,
                        203,
                        38,
                        if processed {
                            "Слушать до"
                        } else {
                            "Слушать после"
                        },
                        3,
                    );
                }
            }
            Idle => {
                self.button(RecordProbe, 46, 418, 201, 38, "Записать 4 секунды", 1);
                self.button(MonitorMic, 260, 418, 244, 38, "Слушать в наушниках", 3);
            }
            Ready(peak) => {
                if self.ui.peak == 0 {
                    self.txt(
                        192,
                        366,
                        243,
                        12,
                        true,
                        if peak == 0 || peak >= 32760 {
                            RED
                        } else {
                            GREEN
                        },
                        &if peak == 0 {
                            "Нет сигнала".into()
                        } else {
                            format!("Пик входа   {:.1} дБ", 20. * (peak as f32 / 32768.).log10())
                        },
                    );
                }
                self.button(RecordProbe, 46, 418, 203, 38, "Записать заново", 0);
                self.button(Listen(false), 261, 418, 205, 38, "Слушать до", 3);
                self.button(Listen(true), 478, 418, 219, 38, "Слушать после", 1);
            }
        }
    }
    fn keys(&mut self, c: &Settings) {
        use Action::Edit;
        use Field::*;
        for (i, key) in c.keys().enumerate() {
            let y = 120 + 54 * i as i32;
            self.panel(26, y, 692, 48);
            self.txt(44, y + 24, 285, 14, true, TXT, ACTIONS[i]);
            if i >= 4 || i == 0 {
                let (f, len) = if i == 0 {
                    (Seconds, c.seconds)
                } else {
                    (QuickLength(i - 4), c.extra_seconds[i - 4])
                };
                self.button(Edit(f), 316, y + 6, 112, 36, &format!("{len} с"), 0);
            }
            self.button(
                Edit(Key(i)),
                444,
                y + 6,
                259,
                36,
                &keyname(key),
                if key.is_empty() { 0 } else { 3 },
            );
        }
        let mb = c.payload_mb();
        let low = mb * 1.05 > c.limit_mb as f32;
        self.txt(
            26,
            456,
            692,
            13,
            true,
            if low { 0xffb48c } else { GREEN },
            &format!(
                "Один буфер   ·   до {} с   ·   около {mb:.1} МБ   ·   лимит {} МБ",
                c.history_seconds(),
                c.limit_mb
            ),
        );
        self.txt(26,478,692,12,false,MUTED,if low{"Лимит обрежет историю. Увеличьте его в разделе «Видео»."}else{"Нажмите на время, чтобы задать длину. Очистите сочетание, чтобы отключить быстрый клип."});
    }
    fn games(&mut self, c: &Settings) {
        let g = c.games.get(self.ui.game);
        self.toggle(11, 26, 123, 334, "Определять игры", c.detect_games);
        self.toggle(12, 383, 123, 335, "Пауза при простое", c.idle_pause);
        self.field(
            Field::Game,
            26,
            170,
            434,
            "Приложение и профиль",
            g.map_or("Выберите игру", |p| p.exe.as_str()),
        );
        self.field(
            Field::IdleMinutes,
            477,
            170,
            241,
            "Время простоя",
            &format!("{} мин", c.idle_minutes),
        );
        if let Some(g) = g {
            self.toggle(13, 26, 240, 390, "Запускать буфер для этой игры", g.arm);
            self.button(Action::DropProfile, 546, 240, 172, 34, "Удалить профиль", 2);
            for (i, (label, val)) in [
                ("Макс. FPS", g.fps),
                ("Битрейт, кбит/с", g.kbps),
                ("Длина клипа, с", g.seconds),
            ]
            .into_iter()
            .enumerate()
            {
                self.field(
                    Field::GameParam(i as u8),
                    26 + i as i32 * 236,
                    289,
                    220,
                    label,
                    &if i == 0 {
                        fps_label(val)
                    } else {
                        val.to_string()
                    },
                );
            }
            self.button(
                Action::SaveProfile,
                26,
                370,
                310,
                37,
                "Скопировать настройки видео",
                0,
            );
            self.txt(
                351,
                389,
                362,
                14,
                true,
                TXT,
                &format!("{}   ·   {}", dims(&g.settings(c)), codec(&g.settings(c))),
            );
        } else {
            self.panel(26, 257, 692, 144);
            self.txt(47, 293, 645, 16, true, TXT, "Настройки для каждой игры");
            self.txt(
                47,
                331,
                645,
                14,
                false,
                MUTED,
                "Выберите процесс из списка открытых окон или одну из известных игр.",
            );
            self.txt(
                47,
                363,
                645,
                14,
                false,
                MUTED,
                "Включите определение игр и автозапуск буфера в нужных профилях.",
            );
        }
        if let Some(g) = g {
            self.toggle(
                15,
                26,
                415,
                300,
                "Весь монитор без рамки",
                g.monitor.is_some(),
            );
            self.txt(
                345,
                432,
                373,
                12,
                false,
                if g.monitor.is_some() { GREEN } else { MUTED },
                if g.monitor.is_some() {
                    "Виден весь экран, даже при Alt+Tab."
                } else {
                    "Только окно игры. Возможна рамка Windows."
                },
            );
        }
        self.toggle(
            22,
            26,
            451,
            692,
            "После сна продолжать запись в новом файле",
            c.resume_record,
        );
    }
    fn gallery(&mut self, c: &crate::clips::Catalog) {
        use Action::*;
        self.field(
            Field::Search,
            26,
            119,
            296,
            "Поиск по имени",
            if c.query.is_empty() {
                "Все записи"
            } else {
                &c.query
            },
        );
        self.field(
            Field::Sort,
            336,
            119,
            213,
            "Сортировка",
            crate::clips::SORT[c.sort],
        );
        self.button(Page(9), 563, 142, 155, 39, "Обновить", 0);
        if c.order.is_empty() {
            self.panel(26, 201, 692, 217);
            self.text(
                26,
                288,
                692,
                18,
                true,
                TXT,
                if !c.loaded {
                    "Читаем папку…"
                } else if c.query.is_empty() {
                    "Записей пока нет"
                } else {
                    "Ничего не найдено"
                },
                true,
            );
            self.text(
                26,
                324,
                692,
                14,
                false,
                MUTED,
                "Здесь появятся клипы и записи из выбранной папки.",
                true,
            )
        }
        for (j, &index) in c.visible().iter().enumerate() {
            let item = &c.items[index];
            let y = 194 + 62 * j as i32;
            let hot = self.hit(Inspect(index), 26, y, 692, 56);
            self.rect(26, y, 692, 56, 10, if hot { 0x282e2c } else { CARD });
            self.rect(33, y + 5, 82, 46, 6, 0x08090b);
            if let Some(image) = &item.thumb {
                let ratio = (82. / image.width() as f32).min(46. / image.height() as f32);
                let transform = Transform::from_row(
                    ratio * self.s,
                    0.,
                    0.,
                    ratio * self.s,
                    (74. - image.width() as f32 * ratio * 0.5) * self.s,
                    (y as f32 + 28. - image.height() as f32 * ratio * 0.5) * self.s,
                );
                self.p.draw_pixmap(
                    0,
                    0,
                    image.as_ref(),
                    &tiny_skia::PixmapPaint::default(),
                    transform,
                    None,
                );
            } else {
                self.text(
                    33,
                    y + 28,
                    82,
                    12,
                    true,
                    MUTED,
                    if item.partial {
                        "СБОЙ"
                    } else if item
                        .path
                        .extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("mkv"))
                    {
                        "MKV"
                    } else {
                        "MP4"
                    },
                    true,
                );
            }
            self.txt(129, y + 18, 454, 14, true, TXT, &item.name);
            let duration = if item.partial {
                "Без индекса".into()
            } else if item.duration == 0 {
                "—".into()
            } else {
                crate::clips::stamp(item.duration)[..8].to_string()
            };
            self.txt(
                129,
                y + 39,
                452,
                12,
                false,
                MUTED,
                &format!(
                    "{}     ·     {}     ·     {:.1} МБ",
                    item.date,
                    duration,
                    item.size as f64 / 1e6
                ),
            );
            self.txt(
                591,
                y + 28,
                121,
                13,
                true,
                GREEN,
                if item.partial {
                    "Восстановить"
                } else {
                    "Открыть"
                },
            );
        }
        self.button(Open, 26, 448, 165, 33, "Папка записей", 0);
        self.txt(
            213,
            465,
            282,
            13,
            false,
            MUTED,
            &format!(
                "{} из {}    ·    Всего {}",
                c.start / 4 + 1,
                c.order.len().div_ceil(4).max(1),
                c.order.len()
            ),
        );
        self.button(BrowseBy(-1), 504, 448, 99, 33, "Назад", 0);
        self.button(BrowseBy(1), 613, 448, 105, 33, "Дальше", 0);
    }
    fn editor(&mut self, c: &crate::clips::Catalog) {
        use crate::clips::stamp;
        use Action::*;
        let item = c.current();
        self.button(BackGallery, 26, 119, 127, 36, "К галерее", 0);
        self.txt(170, 137, 545, 15, true, TXT, &item.name);
        self.rect(26, 169, 376, 211, 10, 0x060709);
        if !c.player {
            self.text(
                26,
                257,
                376,
                14,
                true,
                TXT,
                if item.partial {
                    "Запись была прервана"
                } else {
                    "Предпросмотр недоступен"
                },
                true,
            );
            self.text(
                26,
                289,
                376,
                13,
                false,
                MUTED,
                if item.partial {
                    "Сохраните доступные кадры в MP4"
                } else {
                    "Проверьте наличие кодека в Windows"
                },
                true,
            );
        }
        self.txt(
            422,
            180,
            296,
            13,
            false,
            MUTED,
            &format!("{}   ·   {:.1} МБ", item.date, item.size as f64 / 1e6),
        );
        if !item.partial {
            self.button(Edit(Field::Rename), 422, 204, 176, 36, "Переименовать", 0);
        }
        self.button(DeleteClip, 607, 204, 111, 36, "Удалить", 2);
        self.button(Reveal, 422, 250, 296, 36, "Показать в папке", 0);
        if item.partial
            || item
                .path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("mkv"))
        {
            self.button(
                Export(false),
                422,
                296,
                296,
                36,
                if item.partial {
                    "Восстановить в MP4"
                } else {
                    "Перенести в MP4"
                },
                3,
            );
        }
        if item.partial || item.duration == 0 {
            self.txt(
                26,
                430,
                685,
                14,
                false,
                MUTED,
                if item.partial {
                    "Повреждённый оригинал останется на месте."
                } else {
                    "Для монтажа нужны файлы Flashback с поддерживаемым индексом."
                },
            );
            return;
        }
        if c.player {
            self.button(
                Play,
                422,
                343,
                105,
                36,
                if c.playing {
                    "Пауза"
                } else {
                    "Смотреть"
                },
                0,
            );
        }
        self.txt(
            539,
            361,
            179,
            13,
            true,
            TXT,
            &format!(
                "{} / {}",
                &stamp(c.position)[..8],
                &stamp(item.duration)[..8]
            ),
        );
        let x = |t: u64| 26 + (692. * (t.min(item.duration) as f64 / item.duration as f64)) as i32;
        let l = x(c.a);
        let r = x(c.b);
        self.hit(SeekAt(0), 26, 386, 692, 36);
        self.rect(26, 401, 692, 6, 3, EDGE);
        self.rect(l, 401, (r - l).max(1), 6, 3, GREEN);
        for point in [l, r] {
            self.rect(point - 2, 395, 4, 18, 2, GREEN);
        }
        self.circle(x(c.position), 404, 6, TXT);
        self.button(
            Mark(false),
            26,
            431,
            215,
            40,
            &format!("Начало   {}", stamp(c.a)),
            0,
        );
        self.button(
            Mark(true),
            251,
            431,
            212,
            40,
            &format!("Конец   {}", stamp(c.b)),
            0,
        );
        self.button(Export(true), 473, 431, 245, 40, "Сохранить копию", 1);
    }
    fn updates(&mut self, c: &Settings) {
        self.txt(
            26,
            142,
            432,
            17,
            true,
            TXT,
            &format!(
                "Flashback {}   ·   GitHub Releases",
                env!("CARGO_PKG_VERSION")
            ),
        );
        if self.ui.checking {
            self.txt(516, 142, 198, 14, true, GREEN, "Проверка…");
        } else {
            self.button(Action::Update(false), 512, 123, 206, 38, "Проверить", 0);
        }
        self.toggle(14, 26, 193, 350, "Обновлять автоматически", c.auto_update);
        self.txt(
            397,
            193,
            321,
            13,
            false,
            MUTED,
            "При запуске и раз в сутки в трее",
        );
        self.rect(26, 227, 692, 196, 12, CARD);
        if let Some(release) = self.ui.release.clone() {
            self.txt(
                44,
                252,
                365,
                15,
                true,
                GREEN,
                &format!("Доступна версия {}", release.tag),
            );
            if release.file.is_some() && !self.ui.checking {
                self.button(
                    Action::Update(true),
                    469,
                    236,
                    235,
                    35,
                    "Установить и перезапустить",
                    1,
                );
            } else if release.file.is_none() {
                self.txt(460, 252, 245, 13, false, RED, "Нет подходящего файла");
            }
            for (i, line) in release
                .lines
                .iter()
                .skip(self.ui.notes * 5)
                .take(5)
                .enumerate()
            {
                self.txt(44, 285 + i as i32 * 22, 645, 14, false, TXT, line);
            }
            let count = release.lines.len().div_ceil(5);
            if count > 1 {
                self.txt(
                    44,
                    401,
                    190,
                    12,
                    false,
                    MUTED,
                    &format!("Изменения   ·   {} / {count}", self.ui.notes + 1),
                );
                if self.ui.notes > 0 {
                    self.button(Action::Notes(-1), 500, 387, 96, 29, "Назад", 0);
                }
                if self.ui.notes + 1 < count {
                    self.button(Action::Notes(1), 606, 387, 96, 29, "Дальше", 0);
                }
            }
        } else {
            self.txt(47, 267, 645, 16, true, TXT, "dollar1205/Flashback");
            self.txt(
                47,
                309,
                645,
                14,
                false,
                MUTED,
                "Здесь появятся изменения в новой версии.",
            );
            self.txt(
                47,
                344,
                645,
                14,
                false,
                MUTED,
                "Проверяем SHA-256 и подпись сборки GitHub Actions через Sigstore.",
            );
            self.txt(
                47,
                379,
                645,
                14,
                false,
                MUTED,
                "При неудачном запуске Flashback вернёт прежнюю версию.",
            );
        }
        self.txt(
            26,
            449,
            692,
            13,
            false,
            MUTED,
            "Вход в GitHub не нужен. Перед установкой остановите запись и буфер.",
        );
        self.txt(
            26,
            474,
            692,
            13,
            false,
            MUTED,
            "Ваши настройки сохраняются. Автообновление запускается только при закрытом окне.",
        );
    }
    fn general(&mut self, c: &Settings) {
        self.field_dummy(
            26,
            127,
            "Папка для записей и клипов",
            &c.folder.display().to_string(),
        );
        self.button(Action::Browse, 570, 150, 148, 39, "Изменить", 0);
        self.panel(26, 198, 692, 220);
        for (i, (id, label, on)) in [
            (2, "Запускать в трее при входе в Windows", c.startup),
            (3, "Включать буфер при запуске", c.arm_on_launch),
            (4, "Показывать уведомления", c.notify),
            (16, "Папки по дате и игре", c.organize),
            (19, "Экономия буфера вне игр · адаптивный FPS", c.eco_buffer),
            (
                17,
                "NVENC · повтор с P4 при отказе пресета",
                c.compatible_nvenc,
            ),
            (
                27,
                "Скрывать окно Flashback на скриншотах и при демонстрации",
                c.hide_window_in_capture,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 198 + i as i32 * 31;
            self.toggle(id, 45, y, 653, label, on);
            if i < 6 {
                self.rect(45, y + 32, 653, 1, 0, EDGE);
            }
        }
        self.button(Action::Page(7), 26, 427, 164, 42, "Игры и простой", 0);
        self.button(Action::Page(12), 202, 427, 164, 42, "Адаптация", 0);
        self.button(Action::Page(8), 378, 427, 164, 42, "Обновления", 0);
        self.button(Action::Page(11), 554, 427, 164, 42, "Диагностика", 3);
    }
    fn smart_page(&mut self, c: &Settings) {
        self.txt(26, 137, 495, 17, true, TXT, "Умная запись");
        self.button(Action::Page(12), 548, 119, 170, 35, "Назад", 0);
        for (i, (label, value, info)) in [
            (
                "Автовыбор пресета NVENC",
                c.smart.auto_preset,
                "P2–P5 по разрешению и частоте кадров при запуске.",
            ),
            (
                "Переменный битрейт NVENC",
                c.smart.vbr,
                "Средний битрейт 70% от выбранного пика. Для AMD и Intel остаётся CBR.",
            ),
            (
                "Защита от перегрузки",
                c.smart.protect,
                "При длительной перегрузке снижает FPS до 30 и плавно возвращает частоту.",
            ),
            (
                "Буфер откатов на диске",
                c.disk_history,
                "Файлы в папке TEMP. При ошибке буфер заново заполняется в ОЗУ.",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 175 + i as i32 * 77;
            self.toggle(23 + i as u8, 26, y, 692, label, value);
            self.txt(26, y + 40, 692, 13, false, TXT, info);
        }
    }
    fn adaptive_page(&mut self, c: &Settings) {
        self.txt(26, 137, 290, 17, true, TXT, "Адаптивная частота");
        self.button(Action::Page(13), 340, 119, 194, 35, "Умная запись", 0);
        self.button(Action::Page(5), 548, 119, 170, 35, "К настройкам", 0);
        self.toggle(19, 26, 183, 692, "Экономия буфера вне игр", c.eco_buffer);
        self.toggle(
            20,
            26,
            227,
            692,
            "Сравнивать изображение на GPU",
            c.adaptive.gpu,
        );
        self.field(
            Field::Adaptive(0),
            26,
            284,
            218,
            "Минимум / простой",
            &format!("{} FPS", c.adaptive.low),
        );
        self.field(
            Field::Adaptive(1),
            263,
            284,
            218,
            "Средние изменения",
            &format!("{} FPS", c.adaptive.medium),
        );
        self.field(
            Field::Adaptive(2),
            500,
            284,
            218,
            "Порог полного FPS",
            &format!("{} %", c.adaptive.threshold),
        );
        self.txt(
            26,
            378,
            690,
            13,
            false,
            MUTED,
            "Покой: минимум FPS. Движение: до максимума из раздела «Видео».",
        );
        self.txt(
            26,
            407,
            690,
            13,
            false,
            MUTED,
            "Краткие изменения между кадрами могут пропускаться, как при обычной записи.",
        );
        self.toggle(
            21,
            26,
            431,
            692,
            "NVENC async · эксперимент (+4 GPU-текстуры)",
            c.async_nvenc,
        );
    }
    fn diagnostic_page(&mut self, m: Mode, bytes: usize) {
        let display = &self.ui.diagnostics;
        let r = &display.report;
        let running = m.buffer || m.record;
        let available = r.target_fps > 0;
        let value = |v: Option<f64>, unit: &str| {
            v.map_or_else(|| "—".to_string(), |x| format!("{x:.1} {unit}"))
        };
        let count = |v: u64| {
            if available {
                v.to_string()
            } else {
                "—".to_string()
            }
        };
        let eco = r.eco;
        let throttled = r.throttled;
        let motion = r.motion;
        let pending_nv = r.nvidia.is_some() && display.nvenc.is_none();
        let encode = r.encode_us.map(|(mean, _, _, _)| mean as f64 / 1000.);
        let overload = encode.is_some_and(|v| v * r.target_fps as f64 >= 1000.);
        let cells = [
            ("CPU процесса", value(display.cpu, "%"), false),
            ("ОЗУ процесса", value(display.ram, "МБ"), false),
            (
                "Память GPU · DXGI",
                value(r.vram.map(|v| v as f64 / 1e6), "МБ"),
                false,
            ),
            (
                "NVENC · вся карта",
                if running {
                    display
                        .nvenc
                        .map_or_else(|| "—".to_string(), |n| format!("{n} %"))
                } else {
                    "—".to_string()
                },
                false,
            ),
            (
                "FPS сейчас",
                value(if running { display.rate } else { None }, ""),
                false,
            ),
            ("FPS · среднее", value(r.fps(), ""), false),
            ("Сэкономлено кадров", count(r.held), false),
            ("Пропуски по таймеру", count(r.missed), r.missed > 0),
            ("Повторы изображения", count(r.repeated), false),
            (
                "Кодирование · среднее / P99",
                r.encode_us.map_or_else(
                    || "—".into(),
                    |(mean, _, _, p99)| {
                        format!("{:.1} / {:.1} мс", mean as f64 / 1000., p99 as f64 / 1000.)
                    },
                ),
                overload,
            ),
            (
                "В буфере",
                if m.buffer {
                    format!(
                        "{:.1} МБ · {:.1} с",
                        bytes as f64 / 1e6,
                        r.history_ms as f64 / 1000.
                    )
                } else {
                    "—".into()
                },
                false,
            ),
            (
                "Сохранение клипа",
                r.save_ms
                    .map_or_else(|| "—".into(), |ms| format!("{ms} мс")),
                false,
            ),
        ];
        let title = if !available {
            "Диагностика Flashback".to_string()
        } else {
            r.device.clone()
        };
        let subtitle = if available {
            format!("{}   ·   AAC × {}", r.configuration, r.tracks)
        } else {
            "Включите запись или буфер, чтобы увидеть данные кодировщика.".to_string()
        };
        self.txt(26, 137, 495, 17, true, TXT, &title);
        self.button(Action::Page(5), 548, 119, 170, 35, "К настройкам", 0);
        self.txt(26, 169, 690, 13, false, MUTED, &subtitle);
        for (i, (name, v, alert)) in cells.into_iter().enumerate() {
            let x = 26 + (i as i32 % 3) * 234;
            let y = 185 + (i as i32 / 3) * 64;
            self.panel(x, y, 224, 58);
            self.txt(x + 13, y + 16, 198, 13, false, MUTED, name);
            self.txt(
                x + 13,
                y + 39,
                198,
                17,
                true,
                if alert { RED } else { TXT },
                &v,
            );
        }
        self.txt(
            26,
            451,
            692,
            13,
            true,
            GREEN,
            if running {
                if throttled {
                    "Защита от перегрузки  ·  частота временно снижена"
                } else if eco {
                    "Буфер  ·  адаптивный FPS  ·  обновление раз в секунду"
                } else {
                    "Полная частота  ·  обновление раз в секунду"
                }
            } else if available {
                "Захват остановлен  ·  итог последнего сеанса"
            } else {
                "Ожидание захвата"
            },
        );
        let hint = if overload {
            "Кодирование дольше интервала кадра. Снизьте FPS или выберите более быстрый пресет."
        } else if running && pending_nv {
            "Нет показания NVENC. Доступность счётчика зависит от драйвера NVIDIA."
        } else if running && eco {
            "В простое не ниже 30 FPS при достаточной скорости кодирования."
        } else {
            "FPS относится к записи. NVENC показывает загрузку кодировщика всеми программами."
        };
        if running && eco && motion.is_some() {
            self.txt(
                26,
                474,
                692,
                12,
                false,
                MUTED,
                &format!(
                    "Изменение GPU: {:.2}% выборки · NVENC учитывает все программы",
                    motion.unwrap_or_default()
                ),
            );
        } else {
            self.txt(26, 474, 692, 12, false, MUTED, hint);
        }
    }
    fn field_dummy(&mut self, x: i32, y: i32, k: &str, v: &str) {
        self.txt(x, y + 8, 496, 13, false, MUTED, k);
        self.rect(x, y + 23, 532, 39, 9, CARD);
        self.txt(x + 12, y + 42, 500, 14, true, TXT, v)
    }
    fn overlay(&mut self) {
        self.ui.hit.clear();
        let d = self.ui.modal.take().unwrap();
        let list = !d.options.is_empty();
        let key = d.key();
        for rgb in self.p.data_mut().chunks_exact_mut(4) {
            for v in &mut rgb[..3] {
                *v = (*v as u16 * 77 / 255) as u8
            }
        }
        let y = if list { 46 } else { 172 };
        self.panel(97, y, 550, if list { 475 } else { 226 });
        self.txt(121, y + 32, 453, 17, true, TXT, &d.title);
        self.button(Action::Cancel, 585, y + 16, 40, 32, "×", 0);
        self.rect(121, y + 64, 502, 46, 9, GREEN);
        self.rect(122, y + 65, 500, 44, 8, BG);
        if d.text.is_empty() {
            self.txt(
                136,
                y + 87,
                464,
                15,
                false,
                MUTED,
                if d.field == Field::Size {
                    "Поиск или свой размер, например 1920x800"
                } else if matches!(d.field, Field::Fps | Field::GameParam(0)) {
                    "Выберите или введите свой FPS (30–360)"
                } else if matches!(d.field, Field::Search | Field::Rename) {
                    "Введите текст"
                } else if list {
                    "Поиск…"
                } else if key {
                    "Нажмите сочетание…"
                } else {
                    "Введите число"
                },
            )
        } else {
            self.txt(
                136,
                y + 87,
                464,
                16,
                true,
                if d.replace && !key { GREEN } else { TXT },
                &d.text,
            )
        }
        if list {
            let v = d.matches();
            for (j, &idx) in v.iter().skip(d.first).take(8).enumerate() {
                let sy = y + 122 + j as i32 * 38;
                let hot = self.hit(Action::Choice(idx), 121, sy, 502, 37);
                let sel = d.first + j == d.selected;
                if hot || sel {
                    self.rect(121, sy, 502, 36, 7, if hot { EDGE } else { 0x26352d })
                }
                self.txt(
                    134,
                    sy + 18,
                    478,
                    14,
                    sel,
                    if sel { GREEN } else { TXT },
                    &d.options[idx].1,
                );
            }
            if v.is_empty() {
                if d.custom_value().is_some() {
                    self.button(
                        Action::Submit,
                        121,
                        y + 128,
                        502,
                        42,
                        if d.field == Field::Size {
                            "Задать свой размер"
                        } else {
                            "Задать свой FPS"
                        },
                        3,
                    )
                } else {
                    self.txt(135, y + 152, 490, 14, false, MUTED, "Ничего не найдено")
                }
            }
            self.txt(
                123,
                y + 448,
                500,
                13,
                false,
                MUTED,
                &format!(
                    "Найдено  {}     ·     Стрелки или колесо мыши     ·     Enter",
                    v.len()
                ),
            );
        } else {
            self.txt(
                122,
                y + 134,
                499,
                13,
                false,
                MUTED,
                if key {
                    "Ctrl, Shift, Alt + клавиша или F1–F11. Esc отменяет ввод."
                } else {
                    "Введите значение с клавиатуры и нажмите Enter."
                },
            );
            if key {
                self.button(Action::Clear, 121, y + 164, 126, 39, "Отключить", 0)
            } else {
                self.button(Action::Submit, 470, y + 164, 153, 39, "Готово", 1)
            }
        }
        self.ui.modal = Some(d);
    }
}
pub fn render(panel: &mut Panel, saved: &Settings, mode: Mode, bytes: usize, s: f32) -> Pixmap {
    let (width, height) = ((W as f32 * s).round() as u32, (H as f32 * s).round() as u32);
    let mut pix = panel
        .surface
        .take()
        .filter(|p| p.width() == width && p.height() == height)
        .unwrap_or_else(|| Pixmap::new(width, height).unwrap());
    pix.fill(col(BG));
    panel.hit.clear();
    let d = panel.draft.clone();
    let mut c = Canvas {
        p: pix,
        s,
        ui: panel,
    };
    c.header(mode);
    match c.ui.page {
        0 => {
            let live = c.ui.session.take();
            c.main_page(live.as_deref().unwrap_or(saved), mode, bytes);
            c.ui.session = live;
        }
        1 => c.video(&d),
        2 => c.audio(&d),
        3 => c.microphone(&d, mode),
        4 => c.keys(&d),
        6 => c.dynamics(&d),
        7 => c.games(&d),
        8 => c.updates(&d),
        11 => c.diagnostic_page(mode, bytes),
        12 => c.adaptive_page(&d),
        13 => c.smart_page(&d),
        9 | 10 => {
            if let Some(g) = c.ui.gallery.take() {
                if c.ui.page == 10 && g.selected < g.items.len() {
                    c.editor(&g);
                } else {
                    c.gallery(&g);
                }
                c.ui.gallery = Some(g);
            }
        }
        _ => c.general(&d),
    }
    c.rect(0, 496, W, 1, 0, EDGE);
    let dirty = d != *saved;
    let status = if !c.ui.status.is_empty() {
        c.ui.status.clone()
    } else if dirty {
        "Есть несохранённые изменения".into()
    } else if c.ui.page == 9 {
        "Откройте запись для просмотра или обрезки.".into()
    } else if c.ui.page == 10 {
        "Щёлкните по шкале и задайте границы. Копия сохраняется без перекодирования.".into()
    } else if c.ui.page == 0 {
        format!(
            "Flashback  {}     /     {}     /     {}",
            env!("CARGO_PKG_VERSION"),
            crate::config::gpu(saved.encoder),
            if saved.use_duplication() {
                "DXGI"
            } else {
                "Windows Graphics Capture"
            }
        )
    } else {
        "После настройки нажмите «Применить».".into()
    };
    c.txt(
        26,
        531,
        if dirty { 411 } else { 688 },
        13,
        false,
        if c.ui.error { RED } else { MUTED },
        &status,
    );
    if dirty {
        c.button(Action::Undo, 449, 512, 116, 38, "Отменить", 0);
        c.button(Action::Apply, 576, 512, 142, 38, "Применить", 1)
    }
    if c.ui.modal.is_some() {
        c.overlay()
    }
    c.p
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dialog_selection() {
        let mut d = Dialog::new(Field::Size, "A", "".into(), preselect(Field::Size));
        d.move_by(9);
        assert_eq!(d.first, 2);
        d.input('7');
        assert_eq!(d.first, 0);
        assert!(!d.matches().is_empty());
    }
    #[test]
    fn fps_dialog_auto_manual_and_custom() {
        for field in [Field::Fps, Field::GameParam(0)] {
            let options = preselect(field);
            assert_eq!(options[0].0, "0");
            let mut d = Dialog::new(field, "FPS", "143".into(), options);
            assert_eq!(d.options[d.selected].0, "143");
            for ch in "174".chars() {
                d.input(ch);
            }
            assert_eq!(d.custom_value().as_deref(), Some("174"));
            d.text = "29".into();
            assert!(d.custom_value().is_none());
            assert_eq!(fps_label(0), "По монитору");
        }
    }
    #[test]
    #[ignore = "needs system fonts"]
    fn pages() {
        let load = |weight: &str| {
            FontArc::try_from_vec(
                std::fs::read(format!(
                    "/usr/share/fonts/truetype/artifacts/inter/Inter_{weight}.ttf"
                ))
                .unwrap(),
            )
            .unwrap()
        };
        let c = Settings {
            folder: r"C:\Users\Player\Videos\Flashback".into(),
            ..Settings::default()
        };
        let mut p = Panel::new(&c, [load("400Regular"), load("700Bold")]);
        for i in 0..=25 {
            p.modal = None;
            p.page = if i >= 8 { 3 } else { i % 6 };

            if i >= 8 {
                p.draft.sound[2] = "default".into();
            }
            p.probe = match i {
                9 => ProbeState::Recording,
                10 | 12 => ProbeState::Ready(15784),
                _ => ProbeState::Idle,
            };
            let mode = Mode {
                buffer: i == 6 || i == 11 || i == 21,
                ..Mode::default()
            };
            if i == 12 {
                p.dialog(Field::Tone, preselect(Field::Tone));
            }
            if i == 7 {
                p.dialog(Field::Size, preselect(Field::Size));
            }
            if i >= 19 {
                p.page = 8;
                p.draft = c.clone();
                p.probe = ProbeState::Idle;
                if i == 20 {
                    p.release = Some(std::sync::Arc::new(crate::update::Release {
                        tag: "v0.2.1".to_string(),
                        file: None,
                        lines: vec![
                            "Пример описания новой версии".to_string();
                            7
                        ],
                    }));
                }
            }
            if i == 13 {
                p.page = 6;
            }
            if i == 14 {
                p.page = 7;
                p.draft.detect_games = true;
                p.set(Field::Game, "GTA5.exe").unwrap();
            }
            if i == 15 || i == 16 {
                p.page = if i == 15 { 9 } else { 10 };
                let mut g = crate::clips::Catalog {
                    loaded: true,
                    ..Default::default()
                };
                for j in 0..5 {
                    let name = format!("Clip_2026-12-29_15-04-0{j}.mkv");
                    g.items.push(crate::clips::Item {
                        path: name.clone().into(),
                        name,
                        date: "29.12.2026   15:04".into(),
                        created: j,
                        size: 60_432_156,
                        duration: 1440000,
                        partial: j == 3,
                        thumb: None,
                    });
                }
                g.sort();
                g.select(0);
                g.position = 480000;
                g.a = 120000;
                g.b = 1056000;
                p.gallery = Some(Box::new(g));
            }
            if i == 17 {
                p.page = 8;
            }
            if i == 18 {
                p.page = 3;
                p.peak = 12800;
                p.probe = ProbeState::Monitoring;
            }
            if i == 21 {
                p.page = 11;
                // Synthetic display fixture, never used by live diagnostics.
                let d = &mut p.diagnostics;
                d.report.target_fps = 60;
                d.report.eco = true;
                d.report.device = "Тест интерфейса".into();
                d.report.configuration =
                    "1920 × 1080   ·   60 FPS   ·   NVENC   ·   H.264   ·   P4".into();
                d.report.tracks = 2;
                d.report.elapsed = 60000;
                d.report.frames = 2400;
                d.report.held = 1200;
                d.report.nvidia = Some((1, 0));
                d.nvenc = Some(37);
                d.rate = Some(10.);
            }
            if i == 22 {
                p.page = 2;
                p.draft.sound = ["video".into(), "exe:Discord.exe".into(), "default".into()];
                p.draft.separate = true;
                p.draft.tracks_only = true;
            }
            if i == 25 {
                p.page = 13;
            }
            if i == 24 {
                p.page = 12;
            }
            if i == 23 {
                p.page = 4;
                p.draft.extra_keys = ["F5".into(), "Ctrl+F6".into()];
            }
            let im = render(&mut p, &c, mode, 49_500_000, 1.0);
            if i == 25 {
                for j in 0..4 {
                    assert_eq!(p.at(679, 190 + 77 * j), Some(Action::Toggle(23 + j as u8)));
                }
            }
            if i == 5 {
                assert_eq!(p.at(678, 339), Some(Action::Toggle(19)));
                assert_eq!(p.at(678, 370), Some(Action::Toggle(17)));
                assert_eq!(p.at(678, 401), Some(Action::Toggle(27)));
            }
            if i == 21 {
                assert_eq!(p.at(588, 130), Some(Action::Page(5)));
            }
            if i == 22 {
                assert_eq!(p.at(682, 422), Some(Action::Toggle(18)));
            }
            if i == 24 {
                assert_eq!(p.at(681, 242), Some(Action::Toggle(20)));
            }
            if i == 23 {
                assert_eq!(p.at(508, 410), Some(Action::Edit(Field::Key(5))));
                assert_eq!(p.at(345, 350), Some(Action::Edit(Field::QuickLength(0))));
            }
            assert!(p.hit.len() >= 4);
            if i == 3 {
                assert_eq!(p.at(100, 430), Some(Action::Edit(Field::Sound(2))));
            }
            if i == 8 {
                assert_eq!(p.at(100, 430), Some(Action::RecordProbe));
            }
            if i == 9 {
                assert_eq!(p.at(100, 430), Some(Action::StopProbe));
            }
            if i == 10 {
                assert_eq!(p.at(325, 430), Some(Action::Listen(false)));
                assert_eq!(p.at(610, 430), Some(Action::Listen(true)));
                assert_eq!(p.at(60, 241), Some(Action::Edit(Field::Noise)));
                assert_eq!(p.at(590, 241), Some(Action::Edit(Field::Tone)));
                p.set(Field::Noise, "1").unwrap();
                assert_eq!(p.draft.mic.noise, 1);
                assert!(p.set(Field::Tone, "7").is_err());
            }
            if i == 11 {
                assert_eq!(p.at(100, 430), None);
            }
            if i == 1 {
                assert_eq!(p.at(698, 387), Some(Action::Toggle(5)));
                assert_eq!(p.at(323, 387), Some(Action::Toggle(0)));
                p.draft.source = "win:GTA5.exe|GTA V".into();
                render(&mut p, &c, mode, 0, 1.);
                assert_eq!(p.at(698, 387), None);
                assert_eq!(p.at(323, 387), Some(Action::Toggle(0)));
                p.draft.source = c.source.clone();
            }
            let mut f = format!("P6\n{W} {H}\n255\n").into_bytes();
            for pix in im.data().chunks_exact(4) {
                f.extend(&pix[..3]);
            }
            std::fs::write(std::env::temp_dir().join(format!("fb-ui-{i}.ppm")), f).unwrap();
        }
        for s in [1.25, 1.5, 2.0] {
            let im = render(&mut p, &c, Mode::default(), 0, s);
            assert_eq!(im.width(), (W as f32 * s).round() as u32);
        }
    }
}
