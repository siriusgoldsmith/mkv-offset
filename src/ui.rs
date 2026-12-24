use crate::{
    align::{auto_align, drift_fit},
    decode::{Audio, Block, Progress},
    probe::{Info, Track, probe},
};
use anyhow::Result;
use eframe::egui::*;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    thread,
    time::Duration,
};

const ACCENT: Color32 = Color32::from_rgb(101, 225, 215);
const GOLD: Color32 = Color32::from_rgb(255, 192, 109);
fn timestamp(t: f64) -> String {
    let ms = (t.abs() * 1000.).round() as u64;
    format!(
        "{}{:02}:{:02}:{:02}.{:03}",
        if t < 0. { "−" } else { "" },
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}
fn tempo_command(path: &str, track: &Track, r: f64, d_ms: f64) -> String {
    let shift = track.start * r + d_ms / 1000.;
    let timing = if shift < 0. {
        format!("atrim=start={:.6},asetpts=PTS-STARTPTS", -shift)
    } else {
        format!("adelay={shift:.6}s:all=1")
    };
    format!(
        "ffmpeg -i \"{path}\" -map 0:a:{} -filter:a \"atempo={:.10},asetpts=PTS-STARTPTS,{timing}\" -c:a flac \"B-ajustado.mka\"",
        track.index,
        1. / r
    )
}
fn label(t: &Track) -> String {
    let layout = if t.layout.is_empty() {
        format!("{} canales", t.channels)
    } else {
        t.layout.clone()
    };
    let mut parts = vec![format!("TID {}", t.tid)];
    if !t.language.trim().is_empty() {
        parts.push(t.language.trim().to_owned());
    }
    let rate = t
        .rate
        .parse::<f64>()
        .map(|v| format!("{} kHz", v / 1000.))
        .unwrap_or_default();
    parts.push(
        [t.codec.trim(), t.profile.trim(), layout.trim(), &rate]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    );
    if !t.title.trim().is_empty() {
        parts.push(format!("«{}»", t.title.trim()));
    }
    let mut text = parts.join(" · ");
    if t.default {
        text.push_str(" (predeterminada)");
    }
    text
}

#[path = "captions.rs"]
mod captions;
use crate::subs::Cues;
use captions::{Captions, Comparison};
#[path = "breaks.rs"]
mod breaks;
#[path = "recall.rs"]
mod recall;
#[path = "sweep.rs"]
mod sweep;
use crate::memory::Ident;
#[path = "remux_view.rs"]
mod remux_view;
#[path = "views.rs"]
mod views;
use views::{Analysis, Mode, View};
type Column = [u8; 128];

#[derive(Default)]
struct Pyramid(Vec<Vec<Column>>);

fn merge(out: &mut Column, cols: &[Column]) {
    for col in cols {
        for (m, &v) in out.iter_mut().zip(col) {
            *m = (*m).max(v);
        }
    }
}

impl Pyramid {
    fn new(base: &[Column]) -> Self {
        let mut levels = Vec::new();
        loop {
            let src = levels.last().map_or(base, Vec::as_slice);
            if src.len() < 4 {
                break;
            }
            levels.push(
                src.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|block| {
                        let mut col = [0; 128];
                        merge(&mut col, block);
                        col
                    })
                    .collect(),
            );
        }
        Self(levels)
    }

    fn pixel(&self, base: &[Column], mut l: usize, mut h: usize, level: usize) -> Column {
        let mut out = [0; 128];
        // Solo suben bloques completos. Los extremos se consumen en su nivel exacto.
        for (i, cols) in std::iter::once(base)
            .chain(self.0.iter().map(Vec::as_slice))
            .enumerate()
        {
            let (a, b) = (l.div_ceil(4), h / 4);
            if i == level || a >= b {
                merge(&mut out, &cols[l..h]);
                break;
            }
            merge(&mut out, &cols[l..a * 4]);
            merge(&mut out, &cols[b * 4..h]);
            (l, h) = (a, b);
        }
        out
    }
}

// A y B pueden seleccionar pistas del mismo MKV. Reservar antes de
// lanzar el hilo evita dejar trabajos obsoletos esperando en una cola.
struct Reservation(PathBuf);
static BUSY: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
impl Reservation {
    fn take(path: &std::path::Path) -> Option<Self> {
        let mut busy = BUSY.lock().unwrap();
        if busy.iter().any(|p| p == path) {
            return None;
        }
        busy.push(path.to_owned());
        Some(Self(path.to_owned()))
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        BUSY.lock().unwrap().retain(|p| p != &self.0);
    }
}
enum Event {
    Info(Info, usize, Option<Ident>),
    Ready(Arc<Audio>),
    Chunk(usize, Arc<Block>, Analysis),
    Error(String),
}
#[derive(Default)]
struct Slot {
    sub: Option<usize>,
    cues: Option<Arc<Cues>>,
    captions: Captions,
    picture_rect: Option<Rect>,
    preview: Preview,
    path: PathBuf,
    ident: Option<Ident>,
    // Recién elegido por la persona, no un cambio de pista.
    opened: bool,
    info: Info,
    index: usize,
    pyramids: Vec<Option<Analysis>>,
    manual: Option<(f64, f64)>,
    all: bool,
    active: Option<usize>,
    audio: Option<Arc<Audio>>,
    progress: Arc<Progress>,
    job: Option<Receiver<Event>>,
    error: String,
    detail: Vec<(usize, i16, i16)>,
    contour: Option<TextureHandle>,
    texture: Option<(views::Key, TextureHandle)>,
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.progress.stop()
    }
}
impl Slot {
    fn open(&mut self, path: PathBuf, index: Option<usize>) {
        *self = Self::default();
        self.path = path.clone();
        self.opened = index.is_none();
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);

        thread::spawn(move || {
            let result = (|| -> Result<()> {
                let info = probe(&path)?;
                let ident = Ident::of(&path);
                if info.tracks.is_empty() && !info.subs.is_empty() {
                    tx.send(Event::Info(info, 0, ident))?;
                    return Ok(());
                }
                if info.tracks.is_empty() {
                    tx.send(Event::Info(info, 0, ident))?;
                    anyhow::bail!("El archivo no tiene audio")
                }
                let i = index
                    .unwrap_or_else(|| info.tracks.iter().position(|t| t.default).unwrap_or(0));
                let t = info
                    .tracks
                    .get(i)
                    .ok_or_else(|| anyhow::anyhow!("Pista no disponible"))?
                    .clone();
                let duration = t.end.unwrap_or(info.duration);
                tx.send(Event::Info(info, i, ident))?;
                let a = Audio::empty(t.start, duration);
                anyhow::ensure!(a.len > 0, "Duración de audio desconocida");
                let _ = tx.send(Event::Ready(Arc::new(a)));
                Ok(())
            })();
            if let Err(e) = result {
                let _ = tx.send(Event::Error(format!("{e:#}")));
            }
        });
    }
    fn poll(&mut self, side: usize) -> bool {
        while let Some(job) = &self.job {
            match job.try_recv() {
                Ok(Event::Info(info, index, ident)) => {
                    self.ident = ident;
                    self.info = info;
                    self.index = index;
                    if self.info.tracks.is_empty() && !self.info.subs.is_empty() {
                        self.job = None;
                        if side == 1 {
                            self.select_sub(Some(
                                self.info.subs.iter().position(|s| !s.forced).unwrap_or(0),
                            ));
                        }
                        return true;
                    }
                }
                Ok(Event::Chunk(i, b, pyramid)) => {
                    self.install(i, b, pyramid);
                    self.active = None;
                    self.job = None;
                }
                Ok(Event::Ready(a)) => {
                    self.pyramids = (0..a.blocks.len()).map(|_| None).collect();
                    self.audio = Some(a);
                    self.job = None;
                    return true;
                }
                Ok(Event::Error(e)) => {
                    self.error = e;
                    self.job = None
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error = "Proceso interrumpido".into();
                    self.job = None
                }
                Err(_) => break,
            }
        }
        false
    }
    // Recalcular el próximo pedido en cada cuadro descarta vistas antiguas.
    fn schedule(&mut self, urgent: Option<(f64, f64)>, visible: Option<(f64, f64)>) {
        if self.job.is_some() || !self.error.is_empty() {
            return;
        }
        let Some(a) = &self.audio else { return };
        let missing = |b| a.missing(b);
        if self.manual.and_then(missing).is_none() {
            self.manual = None
        }
        let next = urgent
            .and_then(missing)
            .or_else(|| visible.and_then(missing))
            .or_else(|| self.manual.and_then(missing))
            .or_else(|| {
                if self.all {
                    a.blocks.iter().position(Option::is_none)
                } else {
                    None
                }
            });
        let Some(i) = next else {
            self.all = false;
            return;
        };
        let Some(reservation) = Reservation::take(&self.path) else {
            return;
        };
        let path = self.path.clone();
        let t = self.info.tracks[self.index].clone();
        let mut data = Audio::empty(a.start, a.end());
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        self.active = Some(i);
        self.progress = Arc::default();
        let p = self.progress.clone();
        thread::spawn(move || {
            let event = match data.fill(&path, &t, i..i + 1, &p) {
                Ok(()) => {
                    let b = data.blocks[i].take().unwrap();
                    let pyramid = Analysis::new(&b);
                    Event::Chunk(i, b, pyramid)
                }
                Err(e) => Event::Error(format!("{e:#}")),
            };
            drop(reservation);
            let _ = tx.send(event);
        });
    }
    fn row(&mut self, ui: &mut Ui, i: usize, compare: bool) -> (Rect, bool, bool) {
        let old = self.sub;
        let mut change = None;
        let rect = ui
            .horizontal_wrapped(|ui| {
                ui.colored_label(
                    if i == 0 { ACCENT } else { GOLD },
                    if i == 0 {
                        "A   Referencia"
                    } else {
                        "B   A alinear"
                    },
                );
                if ui.button("Abrir…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter(
                            if i == 0 {
                                "Matroska"
                            } else {
                                "Matroska y subtítulos"
                            },
                            captions::extensions(i),
                        )
                        .pick_file()
                {
                    change = Some((path, None))
                }
                ui.add(
                    Label::new(self.path.file_name().unwrap_or_default().to_string_lossy())
                        .truncate(),
                )
                .on_hover_text(self.path.display().to_string());
                if let Some(index) = self.track_picker(ui, i, compare) {
                    change = Some((self.path.clone(), Some(index)));
                }
                if let Some(a) = &self.audio
                    && (i == 0 || self.sub.is_none())
                {
                    let done = a.blocks.iter().flatten().count();
                    if let Some(k) = self.active.filter(|_| self.job.is_some()) {
                        let lo = a.start + k as f64 * 10.;
                        let clock = |v| timestamp(v).split('.').next().unwrap().to_owned();
                        ui.add(
                            ProgressBar::new(done as f32 / a.blocks.len() as f32)
                                .desired_width(255.)
                                .text(format!(
                                    "Analizando {}–{} ({}/{})",
                                    clock(lo),
                                    clock((lo + 10.).min(a.end())),
                                    done,
                                    a.blocks.len()
                                )),
                        );
                    } else {
                        ui.monospace(timestamp(a.end()));
                    }
                    if (self.all || self.manual.is_some()) && ui.button("Cancelar").clicked() {
                        self.all = false;
                        self.manual = None;
                        self.progress.stop();
                        self.job = None;
                        self.active = None;
                    }
                } else if self.job.is_some() {
                    ui.spinner();
                }
                if !self.error.is_empty() {
                    if self.audio.is_some() && ui.button("Reintentar").clicked() {
                        self.error.clear();
                    }
                    ui.colored_label(Color32::LIGHT_RED, &self.error);
                }
            })
            .response
            .rect;
        if let Some((path, index)) = change {
            self.open(path, index);
            return (rect, true, false);
        }
        (rect, false, old != self.sub)
    }
    fn draw(&mut self, ui: &Ui, r: Rect, left: f64, span: f64, i: usize, view: View) {
        let paint = ui.painter_at(r);
        paint.rect_filled(r, 3., Color32::from_rgb(13, 14, 21));
        let color = if i == 0 { ACCENT } else { GOLD };
        let Some(a) = self.audio.as_ref().filter(|_| i == 0 || self.sub.is_none()) else {
            paint.text(
                r.center(),
                Align2::CENTER_CENTER,
                if i == 1 && self.sub.is_some() || i == 0 && !self.info.subs.is_empty() {
                    ""
                } else if self.job.is_some() {
                    "Preparando audio…"
                } else if i == 0 {
                    "Suelta aquí la referencia A"
                } else {
                    "Suelta aquí el archivo B"
                },
                FontId::proportional(16.),
                Color32::LIGHT_GRAY,
            );
            return;
        };
        let w = (r.width() * ui.ctx().pixels_per_point()).ceil().max(1.) as usize;
        let key = (left, span, w, view);
        let time = |x: usize| left - a.start + span * x as f64 / w as f64;
        if self.texture.as_ref().is_none_or(|t| t.0 != key) {
            self.contour = None;
            self.detail.clear();
            if view.mode == Mode::Spectrum && span < 3. {
                for x in 0..w {
                    let l = (time(x) * 8000.) as usize;
                    let h = ((time(x + 1) * 8000.).ceil() as usize).min(a.len);
                    if l >= h {
                        continue;
                    }
                    let samples = (l..h).filter_map(|n| a.pcm(n));
                    let Some(min) = samples.clone().min() else {
                        continue;
                    };
                    self.detail.push((x, min, samples.max().unwrap()));
                }
            }
            if view.mode != Mode::Spectrum {
                let (image, line) = views::render(self, a, key, color);
                let load = |image| {
                    ui.ctx()
                        .load_texture(format!("audio{i}"), image, TextureOptions::NEAREST)
                };
                self.texture = Some((key, load(image)));
                self.contour = line.map(load);
            } else {
                let palette: [Color32; 256] = std::array::from_fn(magma);
                let level = ((span * 100. / w as f64) as usize).max(1).ilog(4) as usize;
                let mut pixels = vec![Color32::BLACK; w * 128];
                for x in 0..w {
                    let l = (time(x) * 100.) as usize;
                    let h = ((time(x + 1) * 100.).ceil() as usize).min(a.len.div_ceil(80));
                    if l >= h {
                        continue;
                    }
                    let mut max = [0; 128];
                    let mut missing = false;
                    for k in l / 1000..=(h - 1) / 1000 {
                        let (Some(b), Some(p)) = (&a.blocks[k], &self.pyramids[k]) else {
                            missing = true;
                            continue;
                        };
                        let lo = l.saturating_sub(k * 1000);
                        let hi = (h - k * 1000).min(b.spec.len());
                        if lo < hi {
                            merge(&mut max, &[p.spectrum.pixel(&b.spec, lo, hi, level)]);
                        }
                    }
                    if missing {
                        for y in 0..128 {
                            pixels[y * w + x] = views::stripe(x, y);
                        }
                        continue;
                    }
                    for (y, v) in max.iter().enumerate() {
                        pixels[(127 - y) * w + x] = palette[*v as usize]
                    }
                }
                self.texture = Some((
                    key,
                    ui.ctx().load_texture(
                        format!("audio{i}"),
                        ColorImage::new([w, 128], pixels),
                        TextureOptions::NEAREST,
                    ),
                ));
            }
        }
        paint.image(
            self.texture.as_ref().unwrap().1.id(),
            r,
            Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
            Color32::WHITE,
        );
        for &(x, min, max) in &self.detail {
            let y = |v: i16| r.center().y - v as f32 * r.height() / 65536.;
            paint.vline(
                r.left() + x as f32 * r.width() / w as f32,
                y(max)..=y(min),
                (1., color),
            );
        }
        paint.text(
            r.left_top() + vec2(9., 7.),
            Align2::LEFT_TOP,
            if i == 0 { "A" } else { "B" },
            FontId::monospace(17.),
            color,
        );
    }
}
fn magma(v: usize) -> Color32 {
    let stops = [
        [6., 5., 18.],
        [38., 16., 78.],
        [95., 24., 126.],
        [155., 45., 120.],
        [214., 68., 87.],
        [250., 132., 65.],
        [254., 204., 101.],
        [252., 254., 193.],
    ];
    let t = v as f32 * 7. / 255.;
    let j = (t as usize).min(6);
    let channel = |k: usize| (stops[j][k] + (stops[j + 1][k] - stops[j][k]) * (t - j as f32)) as u8;
    Color32::from_rgb(channel(0), channel(1), channel(2))
}
#[derive(Default)]
struct Preview {
    cache: std::collections::VecDeque<Cached>,
    wanted: Option<(f64, std::time::Instant)>,
    running: Option<(f64, Receiver<Result<crate::video::Frame>>)>,
    error: Option<String>,
}
struct Cached {
    number: i64,
    from: f64,
    pts: f64,
    texture: TextureHandle,
    fallback: bool,
}
impl Slot {
    fn preview_at(&mut self, ui: &mut Ui, t: f64) {
        let Some(v) = &self.info.video else {
            ui.label(if self.path.as_os_str().is_empty() {
                "Abre un archivo A"
            } else if self.job.is_some() {
                "Leyendo archivo…"
            } else if !self.error.is_empty() {
                &self.error
            } else {
                "A no tiene video"
            });
            return;
        };
        let fps = v.fps();
        // Fuera del video no hay fotograma: avisar en vez de lanzar ffmpeg y mostrar un error.
        let first = v.start_time.max(0.);
        let last = self.info.duration - if fps > 0. { 1.5 / fps } else { 0. };
        if self.info.duration > 0. && (t < first || t > last) {
            ui.label(format!(
                "Fuera del video ({} – {})",
                timestamp(first),
                timestamp(self.info.duration)
            ));
            return;
        }
        let p = &mut self.preview;
        let number = |t: f64| ((t - v.start_time) * fps).round() as i64;
        if p.wanted.is_none_or(|(old, _)| old != t) {
            p.wanted = Some((t, std::time::Instant::now()));
            p.error = None;
        }
        if let Some((requested, rx)) = &p.running
            && let Ok(result) = rx.try_recv()
        {
            if *requested == t {
                match result {
                    Ok(f) => {
                        let image = ColorImage::from_rgba_unmultiplied([f.w, f.h], &f.rgba);
                        let texture =
                            ui.ctx()
                                .load_texture("preview", image, TextureOptions::LINEAR);
                        p.cache.push_front(Cached {
                            number: number(f.pts),
                            from: t,
                            pts: f.pts,
                            texture,
                            fallback: f.hdr && !f.tonemapped,
                        });
                        p.cache.truncate(48);
                    }
                    Err(e) => p.error = Some(e.to_string()),
                }
            }
            p.running = None;
        }
        // The first PTS >= from is valid throughout [from, pts], even for VFR.
        let key = number(t);
        let hit = p.cache.iter().position(|f| {
            (f.number == key || f.number == key.saturating_add(1) || t == f.from)
                && t >= f.from
                && t <= f.pts
        });
        if let Some(i) = hit
            && i > 0
        {
            let f = p.cache.remove(i).unwrap();
            p.cache.push_front(f);
        }
        if let Some(f) = p.cache.front() {
            let mut size = f.texture.size_vec2();
            size *= ui.available_width() / size.x;
            self.picture_rect = Some(ui.image((f.texture.id(), size)).rect);
            let mut caption = timestamp(f.pts);
            if fps > 0. {
                caption.push_str(&format!(" · fot. ≈ {}", f.number));
            }
            ui.monospace(caption).on_hover_text(format!(
                "#{} · {} · {}×{} · {:.3} fps",
                v.index, v.codec, v.width, v.height, fps
            ));
            if f.fallback {
                ui.colored_label(GOLD, "HDR sin conversión a SDR");
            }
        }
        if let Some(e) = &p.error {
            ui.colored_label(GOLD, e);
        } else if hit.is_none() {
            ui.label("Cargando…");
            let delay = Duration::from_millis(120).saturating_sub(p.wanted.unwrap().1.elapsed());
            if p.running.is_none() {
                if delay.is_zero() {
                    // Both slots can point to the same MKV, even during a track change.
                    static ACTIVE: std::sync::Mutex<Vec<PathBuf>> =
                        std::sync::Mutex::new(Vec::new());
                    {
                        let mut active = ACTIVE.lock().unwrap();
                        if active.contains(&self.path) {
                            ui.ctx().request_repaint_after(Duration::from_millis(30));
                            return;
                        }
                        active.push(self.path.clone());
                    }
                    let (tx, rx) = mpsc::channel();
                    p.running = Some((t, rx));
                    let (path, video, ctx) = (self.path.clone(), v.clone(), ui.ctx().clone());
                    thread::spawn(move || {
                        let result = crate::video::grab(&path, &video, t, 640);
                        ACTIVE.lock().unwrap().retain(|p| p != &path);
                        let _ = tx.send(result);
                        ctx.request_repaint();
                    });
                } else {
                    ui.ctx().request_repaint_after(delay);
                }
            }
        }
    }
}
type Measurement = Result<(f64, f64)>;
#[path = "transport.rs"]
mod transport;
// Historial del offset. Un arrastre o una ráfaga de clics y teclas cuenta como un
// solo paso: se confirma al soltar el botón y tras 400 ms sin cambios.
#[derive(Default)]
struct History {
    done: Vec<f64>,
    undone: Vec<f64>,
    // Pasos olvidados por el límite: así la profundidad de cada paso no cambia.
    dropped: usize,
    settled: f64,
    seen: f64,
    changed: Option<std::time::Instant>,
}
impl History {
    fn observe(&mut self, offset: f64, busy: bool, now: std::time::Instant) {
        if offset != self.seen {
            self.seen = offset;
            self.changed = Some(now);
        }
        if !busy
            && self
                .changed
                .is_none_or(|c| now - c >= Duration::from_millis(400))
        {
            self.commit(offset);
        }
    }
    fn commit(&mut self, offset: f64) {
        if offset != self.settled {
            self.add(offset);
        }
    }
    fn add(&mut self, offset: f64) {
        self.done.push(self.settled);
        if self.done.len() > 500 {
            self.done.remove(0);
            self.dropped += 1;
        }
        self.undone.clear();
        self.settled = offset;
    }
    // Confirma lo pendiente y agrega un paso aunque el offset quede igual.
    fn push(&mut self, old: f64, new: f64) {
        self.commit(old);
        self.add(new);
        self.seen = new;
    }
    fn depth(&self) -> usize {
        self.dropped + self.done.len()
    }
    fn jump(&mut self, offset: f64, undo: bool) -> Option<f64> {
        self.commit(offset);
        let (from, to) = if undo {
            (&mut self.done, &mut self.undone)
        } else {
            (&mut self.undone, &mut self.done)
        };
        let target = from.pop()?;
        to.push(offset);
        (self.settled, self.seen) = (target, target);
        Some(target)
    }
}
#[test]
fn offset_history() {
    let t0 = std::time::Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    let mut h = History::default();
    // Arrastre de 0 a 30 ms: un solo paso aunque pasen 2 s con el botón apretado.
    for (k, v) in [10., 20., 30.].into_iter().enumerate() {
        h.observe(v, true, ms(k as u64 * 1000));
    }
    h.observe(30., false, ms(2100));
    h.observe(30., false, ms(2500));
    // Ráfaga de clics +10, +10: otro paso.
    h.observe(40., false, ms(3000));
    h.observe(50., false, ms(3200));
    h.observe(50., false, ms(3700));
    assert_eq!(h.jump(50., true), Some(30.));
    assert_eq!(h.jump(30., true), Some(0.));
    assert_eq!(h.jump(0., true), None);
    assert_eq!(h.jump(0., false), Some(30.));
    // Un cambio nuevo, aún sin confirmar, se confirma antes de deshacer y borra el rehacer.
    h.observe(31., false, ms(4000));
    assert_eq!(h.jump(31., true), Some(30.));
    assert_eq!(h.jump(30., false), Some(31.));
    assert_eq!(h.jump(31., false), None);
}
fn tick_step(minimum: f64) -> f64 {
    for s in [
        0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1., 2., 5., 10., 15., 30., 60., 120.,
        300., 600., 900., 1800.,
    ] {
        if s >= minimum {
            return s;
        }
    }
    (minimum / 3600.).ceil() * 3600.
}
fn ticks(left: f64, span: f64, width: f32, shift: f64) -> impl Iterator<Item = (f64, f32)> {
    let start = left - shift;
    let step = tick_step(span * 112. / width.max(1.) as f64);
    let first = (start / step).ceil() as i64;
    let last = ((start + span) / step).floor() as i64;
    (first..=last).map(move |i| {
        let t = i as f64 * step;
        (t, ((t - start) / span) as f32 * width)
    })
}
#[test]
fn round_ticks() {
    assert_eq!(tick_step(0.009), 0.01);
    assert_eq!(tick_step(0.07), 0.1);
    assert_eq!(tick_step(1.1), 2.);
    assert_eq!(tick_step(23.), 30.);
    let (t, x) = ticks(0., 5., 1000., -9433.43 / 1000.).next().unwrap();
    assert_eq!(t, 10.);
    assert!((x - 113.314).abs() < 0.001);
}
struct App {
    creator: remux_view::Creator,
    recall: recall::Recall,
    cuts: breaks::Cuts,
    sweep: sweep::Sweep,
    comparison: Comparison,
    play: transport::Transport,
    view: View,
    initial: f64,
    preparing: Option<[f64; 4]>,
    show_b: bool,
    lanes: [Rect; 2],
    slots: [Slot; 2],
    wait_for_idle: bool,
    center: f64,
    span: f64,
    offset: f64,
    fps: f64,
    window: f64,
    range: f64,
    points: Vec<(f64, f64, Option<f64>)>,
    history: History,
    confidence: Option<f64>,
    pending: Option<(f64, Receiver<Measurement>)>,
    message: String,
}
impl Default for App {
    fn default() -> Self {
        Self {
            creator: Default::default(),
            recall: Default::default(),
            cuts: Default::default(),
            sweep: Default::default(),
            comparison: Default::default(),
            play: Default::default(),
            view: View::default(),
            initial: 45.,
            preparing: None,
            show_b: false,
            lanes: [Rect::NOTHING; 2],
            slots: Default::default(),
            wait_for_idle: false,
            center: 30.,
            span: 60.,
            offset: 0.,
            fps: 24000. / 1001.,
            window: 60.,
            range: 10.,
            points: vec![],
            history: History::default(),
            confidence: None,
            pending: None,
            message: String::new(),
        }
    }
}
impl App {
    fn reset(&mut self) {
        self.clear_comparison();
        self.play = Default::default();
        self.offset = 0.;
        self.confidence = None;
        self.history = History::default();
        self.points.clear();
        self.cuts = Default::default();
        self.sweep = Default::default();
        self.recall.detach();
        self.preparing = None;
        self.pending = None;
        self.message.clear();
    }
    fn schedule(&mut self) {
        let needs = self
            .preparing
            .map(|[t, w, r, d]| crate::align::needed(t, w, r, d));
        let visible = [0., self.offset / 1000.].map(|shift| {
            let c = self.center - shift;
            (self.span <= 180.).then_some((c - self.span / 2., c + self.span / 2.))
        });
        self.yield_to_view(needs, visible);
        // Si ambas ranuras comparten archivo, atender la vista antes del barrido.
        let mut order = [0usize, 1];
        order.sort_by_key(|&i| {
            let slot = &self.slots[i];
            let missing = |b| slot.audio.as_ref().and_then(|a| a.missing(b));
            if needs.and_then(|n| missing(n[i])).is_some() {
                0
            } else if visible[i].and_then(missing).is_some() {
                1
            } else if slot.manual.and_then(missing).is_some() {
                2
            } else {
                3
            }
        });
        for i in order {
            if i == 1 && self.sub_mode() {
                continue;
            }
            self.slots[i].schedule(needs.map(|n| n[i]), visible[i]);
        }
        if let Some([t, w, r, d]) = self.preparing {
            if !self.ready() || self.slots.iter().any(|s| !s.error.is_empty()) {
                self.preparing = None;
                return;
            }
            let [a, b] = self.slots.each_ref().map(|s| s.audio.clone().unwrap());
            if [a.as_ref(), b.as_ref()]
                .into_iter()
                .zip(needs.unwrap())
                .all(|(a, b)| a.indices(b).all(|i| a.blocks[i].is_some()))
            {
                self.preparing = None;
                let (tx, rx) = mpsc::channel();
                self.pending = Some((t, rx));
                thread::spawn(move || {
                    let _ = tx.send(auto_align(&a, &b, t, w, r, d));
                });
            }
        }
    }
    fn duration(&self) -> f64 {
        self.slots
            .iter()
            .map(Slot::duration)
            .filter(|&end| end > 0.)
            .reduce(f64::max)
            .unwrap_or(0.5)
    }
    fn fit(&mut self) {
        self.confidence = None;
        self.span = self.duration();
        self.center = self.span / 2.;
    }
    fn poll_slot(&mut self, i: usize) {
        if self.slots[i].poll_cues()
            && self.slots[0].audio.is_none()
            && self.duration() > 0.5
            && self.span <= 0.5
        {
            self.span = self.duration().min(self.initial);
            self.center = self.span / 2.;
        }
        if self.slots[i].poll(i) {
            self.default_comparison();
            self.wait_for_idle = true;
            self.span = self.duration().min(self.initial);
            self.center = self.span / 2.;
        }
    }
    fn limit_pan(&mut self) {
        let mut start = f64::INFINITY;
        let mut end = f64::NEG_INFINITY;
        for (slot, shift) in self.slots.iter().zip([0., self.offset / 1000.]) {
            if slot.sub.is_some() {
                start = start.min(shift);
                end = end.max(slot.duration() + shift);
            }
            if let Some(a) = &slot.audio {
                start = start.min(a.start + shift);
                end = end.max(a.end().max(slot.info.duration) + shift);
            }
        }
        if start <= end {
            self.center = self.center.clamp(start, end);
        }
    }
    fn step_history(&mut self, undo: bool) {
        self.prepare_step();
        if let Some(offset) = self.history.jump(self.offset, undo) {
            self.offset = offset;
            self.confidence = None;
            if !self.step_mark(undo) {
                self.undo_discard();
            }
        }
    }
    fn ready(&self) -> bool {
        self.slots.iter().all(|s| s.audio.is_some())
    }
    fn timeline(&mut self, ui: &mut Ui, height: f32) -> [Rect; 2] {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let mid = r.center().y;
        let lanes = [
            Rect::from_min_max(r.left_top() + vec2(0., 24.), pos2(r.right(), mid - 2.)),
            Rect::from_min_max(pos2(r.left(), mid + 24.), r.right_bottom()),
        ];
        let cursor = ui
            .input(|i| i.pointer.hover_pos())
            // Con otra ventana encima, la rueda y el puntero son de ella.
            .filter(|p| r.contains(*p) && ui.ctx().layer_id_at(*p) == Some(ui.layer_id()));
        let scroll = ui.input(|i| i.smooth_scroll_delta().y);
        if self.wait_for_idle {
            self.wait_for_idle = scroll != 0. || ui.input(|i| i.pointer.any_down());
        } else {
            let before = self.center;
            if let Some(p) = cursor
                && scroll != 0.
            {
                let new = (self.span * (-scroll as f64 * 0.006).exp())
                    .clamp(0.5_f64.min(self.duration()), self.duration());
                self.center += (self.span - new) * ((p.x - r.center().x) / r.width()) as f64;
                self.span = new;
            }
            for (i, &lane) in lanes.iter().enumerate() {
                let resp = ui
                    .interact(lane, ui.scope_id().with(("lane", i)), Sense::drag())
                    .on_hover_cursor(CursorIcon::ResizeHorizontal);
                let dx = resp.drag_delta().x as f64 * self.span / r.width() as f64;
                if resp.dragged_by(PointerButton::Primary) && i == 1 {
                    self.offset += dx * 1000.;
                    self.confidence = None
                } else if resp.dragged() {
                    self.center -= dx
                }
            }
            if self.center != before {
                self.limit_pan();
            }
        }
        let left = self.center - self.span / 2.;
        for (i, lane) in lanes.iter().enumerate() {
            self.slots[i].draw(
                ui,
                *lane,
                left - i as f64 * self.offset / 1000.,
                self.span,
                i,
                self.view,
            )
        }
        if self.sub_mode() {
            self.draw_captions(ui, lanes, left);
        } else if self.view.overlay && self.view.mode != Mode::Spectrum {
            for (i, &lane) in lanes.iter().enumerate() {
                if self.slots[i].audio.is_some()
                    && let Some(line) = &self.slots[1 - i].contour
                {
                    ui.painter_at(lane).image(
                        line.id(),
                        lane,
                        Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                        Color32::WHITE,
                    );
                }
            }
        }
        let paint = ui.painter_at(r);
        for (i, lane) in lanes.iter().enumerate() {
            for (t, dx) in ticks(left, self.span, r.width(), i as f64 * self.offset / 1000.) {
                let x = r.left() + dx;
                paint.text(
                    pos2(x + 3., lane.top() - 21.),
                    Align2::LEFT_TOP,
                    timestamp(t),
                    FontId::monospace(12.),
                    if i == 0 { ACCENT } else { GOLD },
                );
                paint.vline(x, lane.y_range(), (1., Color32::from_white_alpha(35)));
            }
        }
        if let Some(head) = self.play.looping {
            let x = |t: f64| r.center().x + ((t - self.center) / self.span) as f32 * r.width();
            let half = self.play.seconds / 2.;
            let (a, b) = (x(self.center - half), x(self.center + half));
            for lane in lanes {
                paint.rect_filled(
                    Rect::from_x_y_ranges(a..=b, lane.y_range()),
                    0.,
                    Color32::from_white_alpha(16),
                );
            }
            for edge in [a, b] {
                paint.vline(edge, r.y_range(), (1., Color32::from_white_alpha(110)));
            }
            paint.vline(x(head), r.y_range(), (2., Color32::WHITE));
        }
        paint.vline(r.center().x, r.y_range(), (1., ACCENT));
        if let Some(p) = cursor {
            paint.vline(p.x, r.y_range(), (1., Color32::WHITE));
            let t = left + self.span * ((p.x - r.left()) / r.width()) as f64;
            let x = p.x.max(r.left() + 132.).min(r.right() - 132.);
            paint.rect_filled(
                Rect::from_center_size(pos2(x, r.top() + 11.), vec2(264., 22.)),
                3.,
                ACCENT,
            );
            paint.text(
                pos2(x, r.top() + 11.),
                Align2::CENTER_CENTER,
                format!(
                    "A {}   B {}",
                    timestamp(t),
                    timestamp(t - self.offset / 1000.)
                ),
                FontId::monospace(13.),
                Color32::BLACK,
            );
        }
        lanes
    }
    fn controls(&mut self, ui: &mut Ui) {
        self.transport_controls(ui);
        let old = self.offset;
        ui.horizontal_wrapped(|ui| {
            ui.strong("Offset B");
            ui.add(
                DragValue::new(&mut self.offset)
                    .speed(1.)
                    .max_decimals(3)
                    .suffix(" ms"),
            );
            if ui.button("0").clicked() {
                self.offset = 0.;
            }
            for step in [1., 10., 100., 1000. / self.fps] {
                for sign in [-1., 1.] {
                    let text = if step.fract() != 0. || step == 40. {
                        if sign < 0. {
                            "−1 fot.".into()
                        } else {
                            "+1 fot.".into()
                        }
                    } else {
                        format!("{:+}", sign * step)
                    };
                    if ui.button(text).clicked() {
                        self.offset += sign * step
                    }
                }
            }
            ComboBox::from_id_salt("fps")
                .selected_text(format!("{:.3} fps", self.fps))
                .show_ui(ui, |ui| {
                    for (r, s) in [
                        (24000. / 1001., "23.976"),
                        (24., "24"),
                        (25., "25"),
                        (30000. / 1001., "29.97"),
                    ] {
                        ui.selectable_value(&mut self.fps, r, s);
                    }
                });
            if ui.button("Ver todo").clicked() {
                self.fit()
            }
            self.view.controls(ui, self.sub_mode());
        });
        if ui.memory(|m| m.focused().is_none()) {
            let (redo, undo) = ui.input_mut(|i| {
                let redo = i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
                    || i.consume_key(Modifiers::COMMAND, Key::Y);
                (redo, i.consume_key(Modifiers::COMMAND, Key::Z))
            });
            if undo || redo {
                self.step_history(undo);
            }
            ui.input(|i| {
                if i.key_pressed(Key::V) {
                    self.view.next();
                }
                let step = if i.modifiers.ctrl {
                    1000. / self.fps
                } else if i.modifiers.shift {
                    10.
                } else {
                    1.
                };
                self.offset += step
                    * (i.num_presses(Key::ArrowRight) as f64
                        - i.num_presses(Key::ArrowLeft) as f64);
            });
        }
        if old != self.offset {
            self.confidence = None
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Centro A");
            ui.monospace(timestamp(self.center));
            if self.sub_mode() {
                self.caption_controls(ui);
            } else {
                ui.label("Ventana");
                ui.add(
                    DragValue::new(&mut self.window)
                        .range(1.0..=3600.)
                        .suffix(" s"),
                );
                ui.label("Rango ±");
                ui.add(
                    DragValue::new(&mut self.range)
                        .range(0.01..=300.)
                        .suffix(" s"),
                );
                if ui
                    .add_enabled(
                        self.ready() && self.pending.is_none() && self.preparing.is_none(),
                        Button::new(RichText::new("Auto-alinear").color(Color32::BLACK))
                            .fill(ACCENT),
                    )
                    .clicked()
                {
                    self.preparing =
                        Some([self.center, self.window, self.range, self.offset / 1000.]);
                    self.message.clear();
                }
                self.sweep_controls(ui);
            }
            for (undo, name, tip, enabled) in [
                (
                    true,
                    "Deshacer",
                    "Ctrl+Z",
                    !self.history.done.is_empty() || self.offset != self.history.settled,
                ),
                (
                    false,
                    "Rehacer",
                    "Ctrl+Y o Ctrl+Mayús+Z",
                    !self.history.undone.is_empty(),
                ),
            ] {
                if ui
                    .add_enabled(enabled, Button::new(name))
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.step_history(undo);
                }
            }
            if ui
                .add_enabled(self.can_mark(), Button::new("Fijar punto"))
                .clicked()
            {
                self.points.retain(|p| (p.0 - self.center).abs() > 0.0005);
                self.points
                    .push((self.center, self.offset, self.confidence));
                self.points.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            if self.preparing.is_some() {
                ui.label("Analizando tramos para auto-alinear…");
            } else if self.pending.is_some() {
                ui.spinner();
                ui.label("Alineando…");
            }
            if let Some(c) = self.confidence {
                ui.label(format!("Confianza {:.1} %", 100. * c));
            }
            if !self.message.is_empty() {
                ui.colored_label(Color32::LIGHT_RED, &self.message);
            }
        });
    }
    fn results(&mut self, ui: &mut Ui) {
        let mut remove = None;
        ui.horizontal(|ui| {
            ui.strong("Puntos de medición");
            let action = if self.offset > 0. {
                "retrasar B"
            } else if self.offset < 0. {
                "adelantar B"
            } else {
                "sin cambio"
            };
            let s = format!("Offset: {:+.2} ms ({action})", self.offset);
            ui.colored_label(GOLD, s);
            if ui.button("Copiar offset").clicked() {
                ui.ctx().copy_text(format!("{:.3}", self.offset))
            }
        });
        ScrollArea::vertical().max_height(92.).show(ui, |ui| {
            Grid::new("puntos").striped(true).show(ui, |ui| {
                for (j, &(t, d, c)) in self.points.iter().enumerate() {
                    ui.monospace(timestamp(t));
                    ui.monospace(format!("{d:+.3} ms"));
                    ui.label(
                        c.map(|v| format!("Confianza {:.1} %", v * 100.))
                            .unwrap_or_default(),
                    );
                    if ui.button("Ir a").clicked() {
                        self.center = t;
                        self.span = self.span.min(self.initial);
                        self.offset = d;
                        self.confidence = c;
                    }
                    if ui.button("Borrar").clicked() {
                        remove = Some(j)
                    }
                    ui.end_row();
                }
            });
        });
        if let Some(j) = remove {
            self.points.remove(j);
        }
        if let Some(cuts) = &self.comparison.cuts {
            ui.colored_label(GOLD, cuts);
            return;
        }
        let verdict = self.sweep_results(ui);
        if verdict == Some(sweep::Kind::Cuts) || self.cut_results(ui) {
            return;
        }
        let mut d = self.offset;
        let mut factor = String::new();
        let mut ratio = None;
        // Un punto poco fiable no debe inventar una velocidad.
        let fitted: Vec<_> = if self.sub_mode() {
            self.points.iter().map(|p| (p.0, p.1)).collect()
        } else {
            crate::cuts::fitted(&self.points)
        };
        if fitted.len() < self.points.len() {
            ui.small("Los puntos con confianza menor que 12 % difieren y no se usan: mídelos de nuevo en momentos con música o efectos.");
        }
        // Con offset fijo los comandos usan el medido: este ajuste podría contradecirlo.
        if verdict != Some(sweep::Kind::Fixed)
            && let Some(f) = drift_fit(&fitted)
        {
            if f.residual < 5. && (f.r - 1.).abs() < 1e-5 {
                ui.colored_label(
                    ACCENT,
                    format!("Offset constante · residuo máximo {:.2} ms", f.residual),
                );
            } else if self.sub_mode() && captions::steady(&f, &self.points) {
                ui.colored_label(
                    ACCENT,
                    "Offset constante · los puntos difieren menos de 300 ms, lo normal entre subtítulos",
                );
            } else {
                let (o, p) = f.fraction();
                d = f.d_ms;
                ratio = Some(o as f64 / p as f64);
                factor = format!(",{o}/{p}");
                ui.colored_label(GOLD,format!("Un offset fijo no basta · t_A = t_B × {:.8} {:+.2} ms · {:+.2} ms/h · residuo máximo {:.2} ms · {}",f.r,d,f.ms_per_hour,f.residual,f.suggested_ratio.unwrap_or("razón estimada")));
            }
        }
        let b = &self.slots[1];
        if let Some(index) = b.sub {
            b.caption_results(ui, index, d, &factor);
        } else if let Some(track) = b.info.tracks.get(b.index) {
            let path = b.path.display();
            let (tid, ffmpeg) = if let Some(r) = ratio {
                ui.small("Subtítulos: sustituye TID por su ID. En audio, estirar marcas de tiempo puede causar cortes. FFmpeg cambia el tempo sin alterar el tono y aplica el desfase.");
                (
                    "TID".to_owned(),
                    tempo_command(&path.to_string(), track, r, d),
                )
            } else {
                ui.small("El mismo retraso sirve para audios y subtítulos de B.");
                (
                    track.tid.to_string(),
                    format!("ffmpeg -itsoffset {:.6} -i \"{path}\"", d / 1000.),
                )
            };
            for cmd in [
                format!("mkvmerge … --sync {tid}:{d:.0}{factor} \"{path}\""),
                ffmpeg,
            ] {
                ui.horizontal(|ui| {
                    if ui.button("Copiar").clicked() {
                        ui.ctx().copy_text(cmd.clone())
                    }
                    ui.add(Label::new(RichText::new(&cmd).monospace()).truncate())
                        .on_hover_text(cmd);
                });
            }
        }
    }
}
impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.play.tick(ui.ctx(), &mut self.center);
        let state = (self.center, self.offset, self.span);
        if let Some((t, rx)) = &self.pending
            && let Ok(result) = rx.try_recv()
        {
            match result {
                // Un resultado así no se distingue del azar: mejor no mover B.
                Ok((_, c)) if c < crate::cuts::LOW => {
                    self.confidence = None;
                    self.message = "Sin coincidencia clara: el offset no cambió. Prueba en un momento con música o efectos, o con más Rango".into();
                }
                Ok((d, c)) => {
                    self.center = *t;
                    self.offset = d;
                    self.confidence = Some(c);
                }
                Err(e) => self.message = e.to_string(),
            }
            self.pending = None;
        }
        for i in 0..2 {
            self.poll_slot(i);
        }
        self.poll_measure();
        // El resultado espera a que se suelte el botón del ratón y se atienda ese clic: puede
        // estar arrastrando B, que mueve el offset, o pulsando Cancelar.
        if !ui.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
            self.poll_sweep();
        }
        Panel::right("Video A")
            .resizable(true)
            .default_size(420.)
            .min_size(220.)
            .max_size((ui.available_width() - 650.).max(220.))
            .show(ui, |ui| {
                ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Video A");
                    let t = ui
                        .input(|i| i.pointer.hover_pos())
                        .and_then(|p| {
                            self.lanes.iter().find(|r| r.contains(p)).map(|r| {
                                self.center + ((p.x - r.center().x) / r.width()) as f64 * self.span
                            })
                        })
                        .unwrap_or(self.center);
                    self.play.preview(ui, 0, &mut self.slots[0], self.center, t);
                    if let Some(rect) = self.slots[0].picture_rect {
                        let at = match self.play.looping {
                            Some(head) if t == self.center => head,
                            None if self.play.playing() => self.center,
                            _ => t,
                        };
                        self.slots[1].subtitle(ui, rect, at - self.offset / 1000.);
                    }
                    if let Some(v) = &self.slots[0].info.video {
                        let fps = v.fps();
                        ui.add_enabled_ui(fps > 0., |ui| {
                            ui.horizontal(|ui| {
                                for (label, dir) in [("« 1 fot.", -1.), ("1 fot. »", 1.)] {
                                    if ui.button(label).clicked() {
                                        self.center += dir / fps;
                                        self.limit_pan();
                                        self.confidence = None;
                                        ui.ctx().request_repaint();
                                    }
                                }
                            });
                        });
                    }
                    ui.separator();
                    let available = self.slots[1].info.video.is_some();
                    ui.add_enabled(
                        available,
                        Checkbox::new(&mut self.show_b, "Mostrar también B"),
                    );
                    if available && self.show_b {
                        self.play.preview(
                            ui,
                            1,
                            &mut self.slots[1],
                            self.center - self.offset / 1000.,
                            t - self.offset / 1000.,
                        );
                    }
                });
            });
        // Ese clic puede abrir otro archivo: guardar antes lo recién ajustado.
        if ui.input(|i| i.pointer.any_released()) {
            self.sync_memory(true);
        }
        let mut rows = [Rect::NOTHING; 2];
        for (i, row) in rows.iter_mut().enumerate() {
            let compare = self.sub_mode();
            let (r, changed, selected) = self.slots[i].row(ui, i, compare);
            *row = r;
            if changed {
                self.reset()
            } else if selected {
                self.selection_changed(i);
                ui.ctx().request_repaint();
            }
        }

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Análisis inicial:");
            ui.add(
                DragValue::new(&mut self.initial)
                    .range(1..=180)
                    .suffix(" s"),
            );
            if self.span > 180. {
                ui.label("Acerca el zoom para analizar");
                if ui.button("Analizar vista").clicked() {
                    let count = if self.sub_mode() { 1 } else { 2 };
                    for (s, shift) in self.slots[..count]
                        .iter_mut()
                        .zip([0., self.offset / 1000.])
                    {
                        let c = self.center - shift;
                        s.manual = Some((c - self.span / 2., c + self.span / 2.));
                    }
                }
            }
            if ui.button("Analizar todo").clicked() {
                let count = if self.sub_mode() { 1 } else { 2 };
                for s in &mut self.slots[..count] {
                    s.all = true;
                }
            }
            self.recall_notice(ui);
        });
        ui.small("Rueda para ampliar · Arrastra A para navegar y B para ajustar · Botón derecho o central para navegar en ambos carriles");
        let old_center = self.center;
        let lanes = self.timeline(ui, (ui.available_height() - 402.).max(176.));
        self.lanes = lanes;
        if self.center != old_center {
            self.confidence = None;
        }
        let files = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .take(2)
                .collect::<Vec<_>>()
        });
        if !files.is_empty() {
            let pos = ui.input(|i| i.pointer.hover_pos().or(i.pointer.latest_pos()));
            let first = if files.len() == 1 && !captions::accepts(0, &files[0]) {
                1
            } else if files.len() == 2 {
                0
            } else {
                pos.and_then(|p| (0..2).find(|&j| rows[j].contains(p) || lanes[j].contains(p)))
                    .unwrap_or(usize::from(!self.slots[0].path.as_os_str().is_empty()))
            };
            for (i, path) in (first..2).zip(files) {
                if captions::accepts(i, &path) {
                    self.sync_memory(true);
                    self.reset();
                    self.slots[i].open(path, None);
                } else {
                    self.message = "Formato de archivo no admitido".into();
                }
            }
            ui.ctx().request_repaint();
        }
        let before = (self.center, self.offset);
        self.controls(ui);
        ui.separator();
        self.results(ui);
        self.create_mkv(ui);
        self.sync_transport(state, std::time::Instant::now());
        let busy = ui.input(|i| i.pointer.any_down());
        self.history
            .observe(self.offset, busy, std::time::Instant::now());
        if self.offset != self.history.settled {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        self.sync_cuts();
        self.sync_memory(false);
        self.schedule();
        if self
            .slots
            .iter()
            .any(|s| s.job.is_some() || s.captions.loading() || s.all || s.manual.is_some())
            || self.comparison.busy()
            || self.cuts.busy()
            || self.sweep.busy()
            || self.recall.waiting()
            || self.pending.is_some()
            || self.preparing.is_some()
        {
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        }
        if state.1 != self.offset
            || before != (self.center, self.offset)
            || self.center != old_center
        {
            ui.ctx().request_repaint();
        }
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.sync_memory(true);
        self.creator.stop();
    }
}
pub fn run(paths: Vec<String>) -> Result<()> {
    let mut app = App::default();
    app.recall.store = crate::memory::Store::open();
    for (slot, path) in app.slots.iter_mut().zip(paths) {
        slot.open(path.into(), None)
    }
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([1540., 820.])
            .with_min_inner_size([980., 680.]),
        ..Default::default()
    };
    eframe::run_native(
        "mkv-offset",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(Theme::Dark);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pyramid_pixels() {
        let base: Vec<Column> = (0..79)
            .map(|x| std::array::from_fn(|y| ((x * 73 + y * 37) % 251) as u8))
            .collect();
        let pyramid = Pyramid::new(&base);
        assert_eq!(pyramid.0.len(), 3);
        for l in 0..base.len() {
            for h in l + 1..=base.len() {
                let direct: Column =
                    std::array::from_fn(|y| base[l..h].iter().map(|c| c[y]).max().unwrap());
                assert_eq!(pyramid.pixel(&base, l, h, (h - l).ilog(4) as usize), direct);
            }
        }
    }
    #[test]
    fn pal_and_empty_fields() {
        let track = Track {
            index: 2,
            codec: "aac".into(),
            layout: "stereo".into(),
            rate: "48000".into(),
            ..Default::default()
        };
        assert_eq!(label(&track), "TID 0 · aac stereo 48 kHz");
        let cmd = tempo_command("B.mkv", &track, 25025. / 24000., 500.);
        assert!(cmd.contains("-map 0:a:2"));
        assert!(cmd.contains("atempo=0.9590409590"));
        assert!(cmd.contains("adelay=0.500000s"));
    }
    #[test]
    fn fit_both_orders_and_pan() {
        for order in [[0, 1], [1, 0]] {
            let mut app = App::default();
            for i in order {
                app.center = -35.;
                let (tx, rx) = mpsc::channel();
                app.slots[i].job = Some(rx);
                let audio = Audio::empty(i as f64, i as f64 + 1.);
                tx.send(Event::Ready(Arc::new(audio))).unwrap();
                app.poll_slot(i);
            }
            assert_eq!((app.center, app.span), (1., 2.));
            app.center = -50.;
            app.limit_pan();
            assert_eq!(app.center, 0.);
            app.center = 50.;
            app.limit_pan();
            assert_eq!(app.center, 2.);
        }
    }
    fn drag(app: &mut App) {
        let ctx = Context::default();
        let frame = |app: &mut App, events: Vec<EventInput>| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 720.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                app.timeline(ui, 400.);
            });
            out.textures_delta.clear();
            assert!(!out.shapes.is_empty());
        };
        // Tras abrir un archivo, el primer cuadro espera a que se suelte el ratón.
        frame(app, vec![]);
        frame(app, vec![]);
        assert!(app.slots.iter().all(|s| s.texture.is_some()));
        let original = app.center;
        let p = pos2(400., 300.);
        frame(
            app,
            vec![
                EventInput::PointerMoved(p),
                EventInput::PointerButton {
                    pos: p,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        frame(app, vec![EventInput::PointerMoved(p + vec2(55., 0.))]);
        assert!(
            app.offset > 0.,
            "Al arrastrar B a la derecha debe aumentar el offset"
        );
        assert_eq!(app.center, original);
    }
    use eframe::egui::Event as EventInput;
    #[test]
    fn preview_latest_and_lru() {
        let mut slot = Slot::default();
        slot.info.video = Some(crate::probe::Video {
            index: 0,
            ordinal: 0,
            codec: "h264".into(),
            width: 2,
            height: 2,
            sample_aspect_ratio: (1, 1),
            r_frame_rate: (24000, 1001),
            color_transfer: String::new(),
            start_time: 0.,
        });
        let ctx = Context::default();
        let render = |slot: &mut Slot, t| {
            ctx.run_ui(RawInput::default(), |ui| slot.preview_at(ui, t))
                .textures_delta
                .clear();
        };
        let complete = |slot: &mut Slot, t, pts| {
            let (tx, rx) = mpsc::channel();
            slot.preview.running = Some((t, rx));
            tx.send(Ok(crate::video::Frame {
                rgba: vec![255; 16],
                w: 2,
                h: 2,
                pts,
                hdr: false,
                tonemapped: false,
            }))
            .unwrap();
        };
        complete(&mut slot, 10., 10.010);
        render(&mut slot, 61.5);
        assert!(slot.preview.cache.is_empty());
        complete(&mut slot, 61.5, 61.520);
        render(&mut slot, 61.5);
        let first = &slot.preview.cache[0];
        assert_eq!(first.number, 1475);
        let id = first.texture.id();
        complete(&mut slot, 119., 119.036);
        render(&mut slot, 119.);
        assert_ne!(slot.preview.cache[0].texture.id(), id);
        render(&mut slot, 61.5);
        assert_eq!(slot.preview.cache[0].texture.id(), id);
        assert!(slot.preview.running.is_none());
        assert_eq!(slot.preview.cache.len(), 2);
    }
    #[test]
    fn ctrl_z_keys() {
        let mut app = App::default();
        let ctx = Context::default();
        let key = |app: &mut App, key: Key, modifiers: Modifiers| {
            let events = [true, false]
                .map(|pressed| EventInput::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                })
                .to_vec();
            ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| app.controls(ui),
            )
            .textures_delta
            .clear();
        };
        // Un arrastre de B recién soltado, sin esperar a que se confirme.
        app.offset = 120.;
        key(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(app.offset, 0.);
        key(&mut app, Key::Y, Modifiers::COMMAND);
        assert_eq!(app.offset, 120.);
        key(&mut app, Key::Z, Modifiers::COMMAND);
        key(&mut app, Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(app.offset, 120.);
    }
    #[test]
    fn drag_b() {
        let mut app = App::default();
        for slot in &mut app.slots {
            slot.audio = Some(Arc::new(Audio::empty(0., 1.)));
            slot.pyramids = vec![None];
        }
        app.fit();
        drag(&mut app);
    }
    #[test]
    #[ignore = "Requiere ffmpeg, ffprobe y testdata"]
    fn gui_mkv() {
        let mut app = App::default();
        for (slot, path) in app
            .slots
            .iter_mut()
            .zip(["testdata/A.mkv", "testdata/B3_start500.mkv"])
        {
            slot.open(path.into(), Some(0))
        }
        let start = std::time::Instant::now();
        while !app.ready()
            || app.slots.iter().any(|s| {
                s.audio
                    .as_ref()
                    .is_some_and(|a| a.missing((0., 45.)).is_some())
            })
        {
            for i in 0..2 {
                app.poll_slot(i);
            }
            app.schedule();
            for s in &mut app.slots {
                assert!(s.error.is_empty(), "{}", s.error)
            }
            assert!(start.elapsed().as_secs() < 120);
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(app.span, 45.);
        assert!(
            app.slots
                .iter()
                .all(|s| s.audio.as_ref().unwrap().blocks.iter().flatten().count() == 5)
        );
        app.span = 220.;
        app.center = 150.;
        app.schedule();
        assert!(app.slots.iter().all(|s| s.job.is_none()));
        app.preparing = Some([150., 10., 2., -0.5]);
        while app.pending.is_none() {
            for i in 0..2 {
                app.poll_slot(i);
                assert!(app.slots[i].error.is_empty());
            }
            app.schedule();
            assert!(start.elapsed().as_secs() < 120);
            thread::sleep(Duration::from_millis(20));
        }
        let (_, rx) = app.pending.take().unwrap();
        assert!((rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap().0 + 500.).abs() < 2.);
        app.fit();
        drag(&mut app);
    }
}
