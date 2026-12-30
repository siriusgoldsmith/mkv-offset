use crate::{
    align::{auto_align, drift_fit},
    decode::{Audio, Block, Progress},
    lang::{Say, say, t, tf},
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
    let output = t!("B-ajustado.mka", "B-adjusted.mka");
    format!(
        "ffmpeg -i \"{path}\" -map 0:a:{} -filter:a \"atempo={:.10},asetpts=PTS-STARTPTS,{timing}\" -c:a flac \"{output}\"",
        track.index,
        1. / r
    )
}
fn label(t: &Track) -> String {
    let layout = if t.layout.is_empty() {
        tf!("{} canales", "{} channels", t.channels)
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
        parts.push(tf!("«{}»", "\"{}\"", t.title.trim()));
    }
    let mut text = parts.join(" · ");
    if t.default {
        text.push_str(t!(" (predeterminada)", " (default)"));
    }
    text
}

#[path = "theme.rs"]
mod theme;
use theme::{Palette, palette};
#[path = "layout.rs"]
mod layout;
use layout::*;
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
    Error(Say),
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
    error: Say,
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
                    anyhow::bail!(say!("El archivo no tiene audio", "The file has no audio"))
                }
                let i = index
                    .unwrap_or_else(|| info.tracks.iter().position(|t| t.default).unwrap_or(0));
                let t = info
                    .tracks
                    .get(i)
                    .ok_or_else(|| {
                        anyhow::anyhow!(say!("Pista no disponible", "Track not available"))
                    })?
                    .clone();
                let duration = t.end.unwrap_or(info.duration);
                tx.send(Event::Info(info, i, ident))?;
                let a = Audio::empty(t.start, duration);
                anyhow::ensure!(
                    a.len > 0,
                    say!("Duración de audio desconocida", "Unknown audio duration")
                );
                let _ = tx.send(Event::Ready(Arc::new(a)));
                Ok(())
            })();
            if let Err(e) = result {
                let _ = tx.send(Event::Error(Say::of(|| format!("{e:#}"))));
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
                    self.error = say!("Proceso interrumpido", "Process interrupted");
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
                Err(e) => Event::Error(Say::of(|| format!("{e:#}"))),
            };
            drop(reservation);
            let _ = tx.send(event);
        });
    }
    fn row(&mut self, ui: &mut Ui, i: usize, compare: bool) -> (Rect, bool, bool) {
        // A y B usan las mismas medidas: las columnas quedan alineadas.
        const NAME: f32 = 146.;
        const ROLE: f32 = 110.;
        const OPEN: f32 = 58.;
        const STATE: f32 = 200.;
        let old = self.sub;
        let mut change = None;
        let rect = line(ui, |ui| {
            let gap = ui.spacing().item_spacing.x;
            // En una ventana angosta, lo que se hace con cada archivo queda en la ayuda.
            let wide = ui.available_width() > 1000.;
            let role = if wide { ROLE + gap } else { 0. };
            let rest = (ui.available_width() - NAME - role - OPEN - STATE - 4. * gap).max(0.);
            let (file, picker) = (rest * 0.4, rest * 0.6);
            let (name, role, tip) = if i == 0 {
                (
                    t!("A   Video principal", "A   Main video"),
                    t!("(se conserva)", "(source to keep)"),
                    t!(
                        "El archivo que quieres conservar, normalmente el remux. El nuevo MKV lleva su video",
                        "The file you want to keep, usually the remux. The new MKV gets its video"
                    ),
                )
            } else {
                (
                    t!("B   Audio o subtítulos", "B   Audio or subtitles"),
                    t!("(se sincroniza)", "(source to sync)"),
                    t!(
                        "El archivo del que sacas el doblaje o los subtítulos. Se mueve hasta calzar con A",
                        "The file with the dub or subtitles you want. It is moved until it matches A"
                    ),
                )
            };
            let color = palette(ui).side(i);
            cell(ui, NAME, |ui| {
                ui.colored_label(color, name).on_hover_text(tip)
            });
            if wide {
                cell(ui, ROLE, |ui| ui.weak(role).on_hover_text(tip));
            }
            if fixed(ui, OPEN, Button::new(t!("Abrir…", "Open…"))).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter(
                        if i == 0 {
                            "Matroska"
                        } else {
                            t!("Matroska y subtítulos", "Matroska and subtitles")
                        },
                        &crate::system::extensions(captions::extensions(i)),
                    )
                    .pick_file()
            {
                change = Some((path, None))
            }
            cell(ui, file, |ui| {
                let name = self.path.file_name().unwrap_or_default().to_string_lossy();
                let name = Label::new(name).truncate().show_tooltip_when_elided(false);
                ui.add(name).on_hover_text(self.path.display().to_string())
            });
            // Sin pistas no hay selector: el error puede usar su espacio.
            if !self.error.is_empty() && self.info.tracks.is_empty() && self.info.subs.is_empty() {
                cell(ui, picker + gap + STATE, |ui| self.show_error(ui));
            } else {
                if let Some(index) = cell(ui, picker, |ui| self.track_picker(ui, i, compare)) {
                    change = Some((self.path.clone(), Some(index)));
                }
                cell(ui, STATE, |ui| self.state(ui, i));
            }
            ui.max_rect()
        });
        if let Some((path, index)) = change {
            self.open(path, index);
            return (rect, true, false);
        }
        (rect, false, old != self.sub)
    }
    fn show_error(&mut self, ui: &mut Ui) {
        let retry = self.audio.is_some() && ui.button(t!("Reintentar", "Retry")).clicked();
        let color = palette(ui).error;
        brief(ui, RichText::new(&*self.error).color(color));
        if retry {
            self.error.clear();
        }
    }
    /// Duración, avance o error, siempre dentro de la misma celda.
    fn state(&mut self, ui: &mut Ui, i: usize) {
        let audio = self.audio.is_some() && (i == 0 || self.sub.is_none());
        // Cancelar está a mano también si algo falló a mitad del análisis.
        if audio && (self.all || self.manual.is_some()) {
            let mut cancel = false;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                cancel = ui.button(t!("Cancelar", "Cancel")).clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if !self.show_problem(ui) {
                        self.show_progress(ui);
                    }
                });
            });
            if cancel {
                self.all = false;
                self.manual = None;
                self.progress.stop();
                self.job = None;
                self.active = None;
            }
        } else if self.show_problem(ui) {
        } else if self.captions.loading() {
            self.caption_state(ui);
        } else if audio && self.active.is_some() && self.job.is_some() {
            self.show_progress(ui);
        } else if let Some(a) = self.audio.as_ref().filter(|_| audio) {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.monospace(timestamp(a.end()))
            });
        } else if self.job.is_some() {
            ui.spinner();
        }
    }
    /// Devuelve true si había un error que mostrar.
    fn show_problem(&mut self, ui: &mut Ui) -> bool {
        if !self.error.is_empty() {
            self.show_error(ui);
        } else if self.captions.failed() {
            self.caption_state(ui);
        } else {
            return false;
        }
        true
    }
    fn show_progress(&self, ui: &mut Ui) {
        let Some(a) = &self.audio else { return };
        let (done, all) = (a.blocks.iter().flatten().count(), a.blocks.len());
        let part = ProgressBar::new(done as f32 / all as f32);
        let r = bar(
            ui,
            part,
            126.,
            &tf!("Analizando {done}/{all}", "Analyzing {done}/{all}"),
        );
        if let Some(k) = self.active.filter(|_| self.job.is_some()) {
            let lo = a.start + k as f64 * 10.;
            let clock = |v| timestamp(v).split('.').next().unwrap().to_owned();
            r.on_hover_text(format!("{}–{}", clock(lo), clock((lo + 10.).min(a.end()))));
        }
    }
    fn draw(&mut self, ui: &Ui, r: Rect, left: f64, span: f64, i: usize, view: View) {
        let paint = ui.painter_at(r);
        let look = palette(ui);
        paint.rect_filled(r, 3., look.lane);
        let color = look.side(i);
        let Some(a) = self.audio.as_ref().filter(|_| i == 0 || self.sub.is_none()) else {
            paint.text(
                r.center(),
                Align2::CENTER_CENTER,
                if i == 1 && self.sub.is_some() || i == 0 && !self.info.subs.is_empty() {
                    ""
                } else if self.job.is_some() {
                    t!("Preparando audio…", "Preparing audio…")
                } else if i == 0 {
                    t!(
                        "Suelta aquí A: el video principal, el que quieres conservar",
                        "Drop A here: the main video, the one you want to keep"
                    )
                } else {
                    t!(
                        "Suelta aquí B: el archivo con el audio o los subtítulos que quieres pasar a A",
                        "Drop B here: the file with the audio or subtitles you want to add to A"
                    )
                },
                FontId::proportional(16.),
                look.muted,
            );
            return;
        };
        let w = (r.width() * ui.ctx().pixels_per_point()).ceil().max(1.) as usize;
        let key = (left, span, w, view, ui.visuals().dark_mode);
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
                let (image, line) = views::render(self, a, key, i);
                let load = |image| {
                    ui.ctx()
                        .load_texture(format!("audio{i}"), image, TextureOptions::NEAREST)
                };
                self.texture = Some((key, load(image)));
                self.contour = line.map(load);
            } else {
                let palette: [Color32; 256] = std::array::from_fn(|v| look.level(v));
                let level = ((span * 100. / w as f64) as usize).max(1).ilog(4) as usize;
                let mut pixels = vec![look.outside; w * 128];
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
                            pixels[y * w + x] = views::stripe(look.stripes, x, y);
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
        if !ui.visuals().dark_mode {
            // La letra se perdería sobre lo más oscuro del espectrograma claro.
            let back = Rect::from_min_size(r.left_top() + vec2(5., 6.), vec2(18., 21.));
            paint.rect_filled(back, 3., look.lane);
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
#[derive(Default)]
struct Preview {
    cache: std::collections::VecDeque<Cached>,
    wanted: Option<(f64, std::time::Instant)>,
    running: Option<(f64, Receiver<Result<crate::video::Frame>>)>,
    error: Option<Say>,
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
            let text = if self.path.as_os_str().is_empty() {
                t!("Abre un archivo A", "Open a file A")
            } else if self.job.is_some() {
                t!("Leyendo archivo…", "Reading file…")
            } else if !self.error.is_empty() {
                &self.error
            } else {
                t!("A no tiene video", "A has no video")
            };
            picture(ui, None, None, false, text);
            return;
        };
        let fps = v.fps();
        // Fuera del video no hay fotograma: avisar en vez de lanzar ffmpeg y mostrar un error.
        let first = v.start_time.max(0.);
        let last = self.info.duration - if fps > 0. { 1.5 / fps } else { 0. };
        if self.info.duration > 0. && (t < first || t > last) {
            let text = outside(first, self.info.duration);
            picture(ui, Some(v), None, false, &text);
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
                    Err(e) => p.error = Some(Say::of(|| format!("{e}"))),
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
        let front = p.cache.front();
        let loading = p.error.is_none() && hit.is_none();
        let mut notes = Vec::new();
        if front.is_some_and(|f| f.fallback) {
            notes.push(t!("HDR sin conversión a SDR", "HDR not converted to SDR"));
        }
        notes.extend(p.error.as_deref());
        let warn = !notes.is_empty();
        if loading {
            notes.push(t!("Cargando…", "Loading…"));
        }
        let image = front.map(|f| (f.texture.id(), f.pts));
        self.picture_rect = picture(ui, Some(v), image, warn, &notes.join(" · "));
        if loading {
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
    look: theme::Choice,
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
    message: Say,
}
impl Default for App {
    fn default() -> Self {
        Self {
            look: Default::default(),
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
            message: Say::default(),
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
    /// Cómo moverse, sobre cada carril, hasta que se arrastra por primera vez.
    fn draw_hints(&self, ui: &Ui, lanes: [Rect; 2]) {
        let look = palette(ui);
        for (i, lane) in lanes.into_iter().enumerate() {
            let used = self.look.settings.learned[i] || i == 1 && self.offset != 0.;
            if used || self.slots[i].duration() <= 0. {
                continue;
            }
            let text = if i == 0 {
                t!(
                    "Arrastra para moverte por la película · Rueda para acercar o alejar",
                    "Drag to move through the movie · Wheel to zoom in or out"
                )
            } else {
                t!(
                    "Arrastra para mover B hasta que calce con A",
                    "Drag to move B until it matches A"
                )
            };
            let paint = ui.painter_at(lane);
            let font = FontId::proportional(14.);
            let text = paint.layout_no_wrap(text.into(), font, look.on_main);
            let size = text.size() + vec2(20., 8.);
            let place = Rect::from_center_size(lane.center_bottom() - vec2(0., 20.), size);
            paint.rect_filled(place, 4., look.side(i));
            paint.galley(place.min + vec2(10., 4.), text, look.on_main);
        }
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
                    .on_hover_cursor([CursorIcon::Grab, CursorIcon::ResizeHorizontal][i]);
                let dx = resp.drag_delta().x as f64 * self.span / r.width() as f64;
                if resp.dragged_by(PointerButton::Primary) && i == 1 {
                    self.offset += dx * 1000.;
                    self.confidence = None;
                    self.look.settings.learn(1);
                } else if resp.dragged() {
                    self.center -= dx;
                    self.look.settings.learn(0);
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
        let look = palette(ui);
        for (i, lane) in lanes.iter().enumerate() {
            for (t, dx) in ticks(left, self.span, r.width(), i as f64 * self.offset / 1000.) {
                let x = r.left() + dx;
                paint.text(
                    pos2(x + 3., lane.top() - 21.),
                    Align2::LEFT_TOP,
                    timestamp(t),
                    FontId::monospace(12.),
                    look.side(i),
                );
                paint.vline(x, lane.y_range(), (1., look.faint(35)));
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
                    look.faint(16),
                );
            }
            for edge in [a, b] {
                paint.vline(edge, r.y_range(), (1., look.faint(110)));
            }
            paint.vline(x(head), r.y_range(), (2., look.ink));
        }
        paint.vline(r.center().x, r.y_range(), (1., look.a));
        self.draw_hints(ui, lanes);
        if let Some(p) = cursor {
            paint.vline(p.x, r.y_range(), (1., look.ink));
            let t = left + self.span * ((p.x - r.left()) / r.width()) as f64;
            let x = p.x.max(r.left() + 132.).min(r.right() - 132.);
            paint.rect_filled(
                Rect::from_center_size(pos2(x, r.top() + 11.), vec2(264., 22.)),
                3.,
                look.a,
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
                look.on_main,
            );
        }
        lanes
    }
    fn view_row(&mut self, ui: &mut Ui) {
        line(ui, |ui| {
            self.view.controls(ui, self.slots[1].sub.is_some());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(button(ui, say!("Ver todo", "View all"))).clicked() {
                    self.fit()
                }
            });
        });
    }
    fn analysis_row(&mut self, ui: &mut Ui) {
        let count = if self.sub_mode() { 1 } else { 2 };
        line(ui, |ui| {
            tag(ui, say!("Análisis inicial", "Initial analysis"));
            let initial = DragValue::new(&mut self.initial).range(1..=180);
            fixed(ui, 56., initial.suffix(" s"));
            if ui
                .add_enabled(
                    self.span > 180.,
                    button(ui, say!("Analizar vista", "Analyze view")),
                )
                .on_disabled_hover_text(t!(
                    "Con hasta 180 s a la vista se analiza solo",
                    "Up to 180 s in view is analyzed automatically"
                ))
                .clicked()
            {
                for (s, shift) in self.slots[..count]
                    .iter_mut()
                    .zip([0., self.offset / 1000.])
                {
                    let c = self.center - shift;
                    s.manual = Some((c - self.span / 2., c + self.span / 2.));
                }
            }
            if ui
                .add(button(ui, say!("Analizar todo", "Analyze all")))
                .clicked()
            {
                for s in &mut self.slots[..count] {
                    s.all = true;
                }
            }
            if self.recall_notice(ui) {
                return;
            }
            if self.span > 180. {
                brief(
                    ui,
                    t!(
                        "Vista muy amplia: acerca el zoom o pulsa Analizar vista",
                        "View too wide: zoom in or click Analyze view"
                    ),
                );
            } else {
                let help = t!(
                    "Rueda: zoom · Arrastra A: moverte · Arrastra B: ajustar el offset",
                    "Wheel: zoom · Drag A: move around · Drag B: adjust the offset"
                );
                let help = Label::new(RichText::new(help).weak()).truncate();
                ui.add(help.show_tooltip_when_elided(false)).on_hover_text(t!(
                    "Rueda para acercar o alejar · Arrastra A para moverte por la película y B para ajustar el offset · Con el botón derecho o central te mueves desde los dos carriles",
                    "Wheel to zoom in or out · Drag A to move through the movie and B to adjust the offset · With the right or middle button you move from both lanes"
                ));
            }
        });
    }
    // De derecha a izquierda.
    fn history_buttons(&mut self, ui: &mut Ui) {
        for (undo, name, tip, enabled) in [
            (
                false,
                say!("Rehacer", "Redo"),
                t!("Ctrl+Y o Ctrl+Mayús+Z", "Ctrl+Y or Ctrl+Shift+Z"),
                !self.history.undone.is_empty(),
            ),
            (
                true,
                say!("Deshacer", "Undo"),
                "Ctrl+Z",
                !self.history.done.is_empty() || self.offset != self.history.settled,
            ),
        ] {
            if ui
                .add_enabled(enabled, button(ui, name))
                .on_hover_text(tip)
                .clicked()
            {
                self.step_history(undo);
            }
        }
    }
    fn offset_row(&mut self, ui: &mut Ui) {
        const VALUE: f32 = 124.;
        // Cada par mide lo mismo a ambos lados del valor.
        let steps = [
            (1., "1", 36.),
            (10., "10", 42.),
            (100., "100", 48.),
            (1000. / self.fps, t!("1 fot.", "1 fr."), 58.),
        ];
        line(ui, |ui| {
            ui.strong("Offset B");
            let zero = Button::new("0");
            if fixed(ui, 30., zero)
                .on_hover_text(t!("Vuelve a 0 ms", "Goes back to 0 ms"))
                .clicked()
            {
                self.offset = 0.;
            }
            // El valor queda bajo la línea central de los carriles.
            let gap = ui.spacing().item_spacing.x;
            let half = VALUE / 2. + steps.iter().map(|s| s.2 + gap).sum::<f32>();
            let side = ui.max_rect().center().x - half;
            ui.add_space((side - ui.cursor().left()).max(0.));
            for (step, name, width) in steps.iter().rev() {
                if fixed(ui, *width, Button::new(format!("−{name}"))).clicked() {
                    self.offset -= step;
                }
            }
            let value = DragValue::new(&mut self.offset).speed(1.).max_decimals(3);
            fixed(ui, VALUE, value.suffix(" ms"));
            for (step, name, width) in steps {
                if fixed(ui, width, Button::new(format!("+{name}"))).clicked() {
                    self.offset += step;
                }
            }
            ui.add_space((ui.available_width() - 100.).max(0.));
            cell(ui, 100., |ui| {
                ComboBox::from_id_salt("fps")
                    .width(100.)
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
                    })
            });
        });
    }
    fn measure_row(&mut self, ui: &mut Ui) {
        let subs = self.sub_mode();
        let whole = subs && self.slots[0].sub.is_some();
        line(ui, |ui| {
            tag(ui, say!("Centro A", "Center A"));
            cell(ui, 104., |ui| ui.monospace(timestamp(self.center)));
            let (window, range) = if subs {
                (&mut self.comparison.window, &mut self.comparison.range)
            } else {
                (&mut self.window, &mut self.range)
            };
            for (name, value, limits) in [
                (say!("Ventana", "Window"), window, 1.0..=3600.),
                (say!("Rango ±", "Range ±"), range, 0.01..=300.),
            ] {
                tag(ui, name);
                cell(ui, 62., |ui| {
                    ui.add_enabled_ui(!whole, |ui| {
                        fixed(ui, 62., DragValue::new(value).range(limits).suffix(" s"))
                            .on_disabled_hover_text(t!(
                                "Contra un subtítulo se usa la pista completa",
                                "The full track is used against a subtitle"
                            ))
                    })
                });
            }
            let look = palette(ui);
            let name = say!("Auto-alinear", "Auto-align");
            let align =
                Button::new(RichText::new(&*name).color(look.on_main)).min_size(room(ui, &name));
            if ui
                .add_enabled(self.can_align(), align.fill(look.a))
                .clicked()
            {
                if subs {
                    self.start_measure();
                } else {
                    self.preparing =
                        Some([self.center, self.window, self.range, self.offset / 1000.]);
                    self.message.clear();
                }
            }
            if ui
                .add_enabled(
                    self.can_mark(),
                    button(ui, say!("Fijar punto", "Add point")),
                )
                .clicked()
            {
                self.points.retain(|p| (p.0 - self.center).abs() > 0.0005);
                self.points
                    .push((self.center, self.offset, self.confidence));
                self.points.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            if subs {
                self.comparison_state(ui);
            } else {
                self.sweep_controls(ui);
            }
        });
    }
    /// Una sola línea para todo lo que va y viene.
    fn notices(&self, ui: &mut Ui) {
        line(ui, |ui| {
            let busy = if self.preparing.is_some() {
                Some(t!(
                    "Analizando tramos para auto-alinear…",
                    "Analyzing sections to auto-align…"
                ))
            } else {
                self.pending.as_ref().map(|_| t!("Alineando…", "Aligning…"))
            };
            let look = palette(ui);
            let mut errors = vec![(look.error, &self.message), (look.b, &self.play.error)];
            errors.retain(|e| !e.1.is_empty());
            if busy.is_none()
                && !self.play.loading
                && self.confidence.is_none()
                && errors.is_empty()
            {
                brief(ui, RichText::new(t!(
                    "Flechas: ±1 ms · Mayús: ±10 ms · Ctrl: 1 fotograma · Espacio: reproducir · R: repetir · V: vista",
                    "Arrows: ±1 ms · Shift: ±10 ms · Ctrl: 1 frame · Space: play · R: loop · V: view"
                )).weak());
                return;
            }
            if let Some(text) = busy {
                ui.spinner();
                ui.label(text);
            }
            if self.play.loading {
                ui.label(t!("Cargando…", "Loading…"));
            }
            if let Some(c) = self.confidence {
                ui.label(tf!("Confianza {:.1} %", "Confidence {:.1}%", 100. * c));
            }
            // Si hay dos mensajes, cada uno tiene su mitad.
            let gap = ui.spacing().item_spacing.x;
            let width = ui.available_width() / errors.len().max(1) as f32 - gap;
            for (color, text) in errors {
                cell(ui, width, |ui| {
                    brief(ui, RichText::new(&**text).color(color))
                });
            }
        });
    }
    fn controls(&mut self, ui: &mut Ui) {
        self.transport_controls(ui);
        let old = self.offset;
        self.offset_row(ui);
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
        self.measure_row(ui);
        self.notices(ui);
    }
    fn results(&mut self, ui: &mut Ui) {
        let size = vec2(ui.available_width(), RESULTS);
        area(ui, size, Layout::left_to_right(Align::Min), |ui| {
            // Mitad y mitad, salvo que no quepa la fila de un punto.
            let half = (ui.available_width() / 2.).max(454.);
            column(ui, vec2(half, RESULTS), |ui| self.point_list(ui));
            let rest = vec2(ui.available_width(), RESULTS);
            column(ui, rest, |ui| self.offset_results(ui));
        });
    }
    fn point_list(&mut self, ui: &mut Ui) {
        line(ui, |ui| {
            ui.strong(t!("Puntos de medición", "Measured points"))
        });
        let mut remove = None;
        let scroll = ScrollArea::vertical().id_salt("puntos").auto_shrink(false);
        scroll.show(ui, |ui| {
            if self.points.is_empty() {
                // Con subtítulos en B no existe ese botón.
                ui.weak(if self.sub_mode() {
                    t!(
                        "Aún no hay puntos. Usa Fijar punto",
                        "No points yet. Use Add point"
                    )
                } else {
                    t!(
                        "Aún no hay puntos. Usa Fijar punto o Medir toda la película",
                        "No points yet. Use Add point or Measure whole movie"
                    )
                });
            }
            for (j, &(t, d, c)) in self.points.iter().enumerate() {
                line(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 6.;
                    if j % 2 == 1 {
                        let stripe = ui.visuals().faint_bg_color;
                        ui.painter().rect_filled(ui.max_rect(), 0., stripe);
                    }
                    cell(ui, 102., |ui| ui.monospace(timestamp(t)));
                    cell(ui, 112., |ui| ui.monospace(format!("{d:+.3} ms")));
                    cell(ui, 113., |ui| {
                        if let Some(v) = c {
                            ui.label(tf!("Confianza {:.1} %", "Confidence {:.1}%", v * 100.));
                        }
                    });
                    if ui.add(button(ui, say!("Ir a", "Go to"))).clicked() {
                        self.center = t;
                        self.span = self.span.min(self.initial);
                        self.offset = d;
                        self.confidence = c;
                    }
                    if ui.add(button(ui, say!("Borrar", "Delete"))).clicked() {
                        remove = Some(j)
                    }
                });
            }
        });
        if let Some(j) = remove {
            self.points.remove(j);
        }
    }
    fn offset_results(&mut self, ui: &mut Ui) {
        line(ui, |ui| {
            let action = if self.offset > 0. {
                t!("retrasar B", "delay B")
            } else if self.offset < 0. {
                t!("adelantar B", "advance B")
            } else {
                t!("sin cambio", "no change")
            };
            let s = format!("Offset: {:+.2} ms ({action})", self.offset);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(button(ui, say!("Copiar offset", "Copy offset")))
                    .clicked()
                {
                    ui.ctx().copy_text(format!("{:.3}", self.offset))
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let color = palette(ui).b;
                    brief(ui, RichText::new(s).color(color))
                });
            });
        });
        let size = vec2(ui.available_width(), VERDICT);
        let model = column(ui, size, |ui| {
            let scroll = ScrollArea::vertical().id_salt("veredicto");
            let scroll = scroll.auto_shrink(false);
            scroll.show(ui, |ui| self.verdict_text(ui)).inner
        });
        let Some((d, ratio)) = model else { return };
        let factor = ratio.map_or_else(String::new, |(o, p)| format!(",{o}/{p}"));
        let b = &self.slots[1];
        if let Some(index) = b.sub {
            b.caption_results(ui, index, d, &factor);
        } else if let Some(track) = b.info.tracks.get(b.index) {
            let path = b.path.display();
            let (note, tid, ffmpeg) = if let Some((o, p)) = ratio {
                (
                    t!(
                        "Subtítulos: sustituye TID por su ID. En audio, estirar marcas de tiempo puede causar cortes. FFmpeg cambia el tempo sin alterar el tono y aplica el desfase.",
                        "Subtitles: replace TID with their ID. For audio, stretching timestamps can cause gaps. FFmpeg changes the tempo without altering the pitch and applies the offset."
                    ),
                    "TID".to_owned(),
                    tempo_command(&path.to_string(), track, o as f64 / p as f64, d),
                )
            } else {
                (
                    t!(
                        "El mismo retraso sirve para audios y subtítulos de B.",
                        "The same delay works for audio and subtitles from B."
                    ),
                    track.tid.to_string(),
                    format!("ffmpeg -itsoffset {:.6} -i \"{path}\"", d / 1000.),
                )
            };
            let mkvmerge = format!("mkvmerge … --sync {tid}:{d:.0}{factor} \"{path}\"");
            command_list(ui, note, vec![mkvmerge, ffmpeg]);
        }
    }
    /// Devuelve el desfase y la razón para los comandos, o nada si hay cortes.
    fn verdict_text(&mut self, ui: &mut Ui) -> Option<(f64, Option<(i64, i64)>)> {
        if let Some(cuts) = &self.comparison.cuts {
            ui.colored_label(palette(ui).b, &**cuts);
            return None;
        }
        let verdict = self.sweep_results(ui);
        if verdict == Some(sweep::Kind::Cuts) || self.cut_results(ui) {
            return None;
        }
        let mut model = (self.offset, None);
        // Un punto poco fiable no debe inventar una velocidad.
        let fitted: Vec<_> = if self.sub_mode() {
            self.points.iter().map(|p| (p.0, p.1)).collect()
        } else {
            crate::cuts::fitted(&self.points)
        };
        let doubtful = fitted.len() < self.points.len();
        if doubtful {
            ui.small(t!(
                "Los puntos con confianza menor que 12 % difieren y no se usan: mídelos de nuevo en momentos con música o efectos.",
                "Points with confidence below 12% differ and are not used: measure them again at moments with music or effects."
            ));
        }
        // Con offset fijo los comandos usan el medido: este ajuste podría contradecirlo.
        if verdict != Some(sweep::Kind::Fixed)
            && let Some(f) = drift_fit(&fitted)
        {
            if f.residual < 5. && (f.r - 1.).abs() < 1e-5 {
                ui.colored_label(
                    palette(ui).a,
                    tf!(
                        "Offset constante · residuo máximo {:.2} ms",
                        "Constant offset · max residual {:.2} ms",
                        f.residual
                    ),
                );
            } else if self.sub_mode() && captions::steady(&f, &self.points) {
                ui.colored_label(
                    palette(ui).a,
                    t!(
                        "Offset constante · los puntos difieren menos de 300 ms, lo normal entre subtítulos",
                        "Constant offset · the points differ by less than 300 ms, normal between subtitles"
                    ),
                );
            } else {
                let d = f.d_ms;
                model = (d, Some(f.fraction()));
                let ratio = f.ratio();
                ui.colored_label(palette(ui).b,tf!(
                        "Un offset fijo no basta · t_A = t_B × {:.8} {:+.2} ms · {:+.2} ms/h · residuo máximo {:.2} ms · {ratio}",
                        "A fixed offset is not enough · t_A = t_B × {:.8} {:+.2} ms · {:+.2} ms/h · max residual {:.2} ms · {ratio}",
                        f.r,
                        d,
                        f.ms_per_hour,
                        f.residual
                    ));
            }
        } else if verdict.is_none() && !doubtful {
            ui.weak(
                if self.slots.iter().any(|s| s.path.as_os_str().is_empty()) {
                    t!("Abre A y B para medir", "Open A and B to measure")
                } else if self.points.len() == 1 {
                    t!(
                        "Fija otro punto lejos del primero para comprobar el offset",
                        "Add another point far from the first to check the offset"
                    )
                } else if self.sub_mode() {
                    t!(
                        "Usa Auto-alinear para medir el offset",
                        "Use Auto-align to measure the offset"
                    )
                } else {
                    t!(
                        "Usa Auto-alinear, o Medir toda la película para comprobarla entera",
                        "Use Auto-align, or Measure whole movie to check all of it"
                    )
                },
            );
        }
        Some(model)
    }
    fn body(&mut self, ui: &mut Ui) {
        self.look.sync(ui);
        self.play.tick(ui.ctx(), &mut self.center);
        let state = (self.center, self.offset, self.span);
        if let Some((t, rx)) = &self.pending
            && let Ok(result) = rx.try_recv()
        {
            match result {
                // Un resultado así no se distingue del azar: mejor no mover B.
                Ok((_, c)) if c < crate::cuts::LOW => {
                    self.confidence = None;
                    self.message = say!(
                        "Sin coincidencia clara: el offset no cambió. Prueba en un momento con música o efectos, o con más Rango",
                        "No clear match: offset unchanged. Try a moment with music or effects, or a larger Range"
                    );
                }
                Ok((d, c)) => {
                    self.center = *t;
                    self.offset = crate::align::clean(d);
                    self.confidence = Some(c);
                }
                Err(e) => self.message = Say::of(|| format!("{e}")),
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
            // La columna izquierda necesita 840 px y sus márgenes.
            .max_size((ui.available_width() - 840. - 2. * MARGIN).max(220.))
            .show(ui, |ui| {
                // El título y el pie no se desplazan con lo demás.
                line(ui, |ui| {
                    ui.heading("Video A");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.look.button(ui)
                    });
                });
                let content = |ui: &mut Ui| {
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
                    let fps = self.slots[0].info.video.as_ref().map_or(0., |v| v.fps());
                    line(ui, |ui| {
                        let gap = ui.spacing().item_spacing.x;
                        ui.add_space((ui.available_width() - 2. * 72. - gap) / 2.);
                        ui.add_enabled_ui(fps > 0., |ui| {
                            for (label, dir) in [
                                (t!("« 1 fot.", "« 1 frame"), -1.),
                                (t!("1 fot. »", "1 frame »"), 1.),
                            ] {
                                if fixed(ui, 72., Button::new(label)).clicked() {
                                    self.center += dir / fps;
                                    self.limit_pan();
                                    self.confidence = None;
                                    ui.ctx().request_repaint();
                                }
                            }
                        });
                    });
                    ui.separator();
                    let available = self.slots[1].info.video.is_some();
                    ui.add_enabled(
                        available,
                        Checkbox::new(&mut self.show_b, t!("Mostrar también B", "Show B too")),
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
                };
                let foot = ROW + ui.spacing().item_spacing.y;
                let size = vec2(ui.available_width(), ui.available_height() - foot);
                area(ui, size, Layout::top_down(Align::Min), |ui| {
                    ScrollArea::vertical().auto_shrink(false).show(ui, content)
                });
                line(ui, |ui| self.look.foot(ui));
            });
        // Ese clic puede abrir otro archivo: guardar antes lo recién ajustado.
        if ui.input(|i| i.pointer.any_released()) {
            self.sync_memory(true);
        }
        let inside = ui.available_rect_before_wrap().shrink(MARGIN);
        let ui = &mut ui.new_child(UiBuilder::new().max_rect(inside));
        ui.spacing_mut().item_spacing.y = GAP;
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

        rule(ui);
        // Antes de Ver todo, que también mueve el centro.
        let old_center = self.center;
        self.view_row(ui);
        self.analysis_row(ui);
        let lanes = self.timeline(ui, (ui.available_height() - BOTTOM).max(176.));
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
                    self.message =
                        say!("Formato de archivo no admitido", "Unsupported file format");
                }
            }
            ui.ctx().request_repaint();
        }
        let before = (self.center, self.offset);
        self.controls(ui);
        rule(ui);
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
}
impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.body(ui);
        theme::follow_links(ui.ctx());
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.sync_memory(true);
        self.creator.stop();
    }
}
pub fn run(paths: Vec<String>) -> Result<()> {
    crate::tools::prepare();
    let mut app = App::default();
    app.recall.store = crate::memory::Store::open();
    app.look = theme::Choice::open();
    for (slot, path) in app.slots.iter_mut().zip(paths) {
        slot.open(path.into(), None)
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?;
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_app_id("mkv-offset")
            .with_icon(icon)
            .with_inner_size([1540., 820.])
            .with_min_inner_size([1100., 680.]),
        ..Default::default()
    };
    eframe::run_native(
        "mkv-offset",
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx, app.look.settings.dark);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::{self, Lang};
    pub struct Text {
        pub text: String,
        pub rect: Rect,
        pub clip: Rect,
        pub cut: bool,
    }
    pub fn texts(out: &FullOutput) -> Vec<Text> {
        fn walk(shape: &Shape, clip: Rect, all: &mut Vec<Text>) {
            match shape {
                Shape::Vec(list) => list.iter().for_each(|s| walk(s, clip, all)),
                Shape::Text(t) => all.push(Text {
                    text: t.galley.text().into(),
                    rect: t.galley.rect.translate(t.pos.to_vec2()),
                    clip,
                    cut: t.galley.elided,
                }),
                _ => {}
            }
        }
        let mut all = vec![];
        for s in &out.shapes {
            walk(&s.shape, s.clip_rect, &mut all);
        }
        all
    }
    // Lo que tiene que estar siempre en el mismo sitio, en cualquier estado.
    const STILL: [[&str; 2]; 46] = [
        ["A   Video principal", "A   Main video"],
        ["B   Audio o subtítulos", "B   Audio or subtitles"],
        ["Abrir…", "Open…"],
        ["Vista", "View"],
        ["Espectrograma", "Spectrogram"],
        ["Onda", "Waveform"],
        ["Transitorios", "Transients"],
        ["dB", "dB"],
        ["Lineal", "Linear"],
        ["Superponer", "Overlay"],
        ["Ver todo", "View all"],
        ["Análisis inicial", "Initial analysis"],
        ["45", "45"],
        ["Analizar vista", "Analyze view"],
        ["Analizar todo", "Analyze all"],
        ["Repetir tramo", "Loop section"],
        ["3.0", "3.0"],
        ["Suena", "Listen to"],
        ["Volumen", "Volume"],
        ["Deshacer", "Undo"],
        ["Rehacer", "Redo"],
        ["Offset B", "Offset B"],
        ["−1 fot.", "−1 fr."],
        ["−100", "−100"],
        ["−10", "−10"],
        ["−1", "−1"],
        ["+1", "+1"],
        ["+10", "+10"],
        ["+100", "+100"],
        ["+1 fot.", "+1 fr."],
        ["23.976 fps", "23.976 fps"],
        ["Centro A", "Center A"],
        ["Ventana", "Window"],
        ["Rango ±", "Range ±"],
        ["Auto-alinear", "Auto-align"],
        ["Fijar punto", "Add point"],
        ["Puntos de medición", "Measured points"],
        ["Copiar offset", "Copy offset"],
        ["Crear MKV…", "Create MKV…"],
        ["Nuevo", "New"],
        ["Video A", "Video A"],
        ["« 1 fot.", "« 1 frame"],
        ["1 fot. »", "1 frame »"],
        ["Mostrar también B", "Show B too"],
        ["GitHub", "GitHub"],
        [theme::VERSION, theme::VERSION],
    ];
    // Lo único que cambia de texto con el tema: claro y oscuro.
    const THEME: [[&str; 2]; 2] = [["Modo oscuro", "Dark mode"], ["Modo claro", "Light mode"]];
    const SCREENS: [(Vec2, bool); 4] = [
        (vec2(1540., 820.), false),
        (vec2(1540., 820.), true),
        (vec2(1100., 680.), false),
        (vec2(1100., 680.), true),
    ];
    // Lo que se escribe igual en los dos idiomas. Los comandos, por su comienzo.
    const SAME: [&str; 15] = [
        "GitHub",
        theme::VERSION,
        "Video A",
        "Offset B",
        "A",
        "B",
        "dB",
        "ms",
        "s",
        "a.mkv",
        "b.mkv",
        "salida.mkv",
        "TID 0",
        "Audio 1 · A_AC3",
        "No",
    ];
    const COMMANDS: [&str; 2] = ["mkvmerge …", "ffmpeg -"];
    /// Dibuja lo mismo en los dos idiomas: nada con letras se repite y el inglés no se recorta
    /// donde el español cabe.
    pub fn translated(state: &str, draw: impl Fn() -> Vec<Text>) {
        let [es, en] = Lang::ALL.map(|l| lang::with(l, &draw));
        for t in &en {
            let text = t.text.trim();
            let number = text.trim_end_matches(" ms").trim_end_matches(" fps");
            let known = SAME.contains(&text) || COMMANDS.iter().any(|c| text.starts_with(c));
            assert!(
                known
                    || !number.contains(char::is_alphabetic)
                    || es.iter().all(|e| e.text.trim() != text),
                "{state}: «{text}» sale igual en los dos idiomas"
            );
        }
        let lost = |all: &[Text]| {
            let out = |t: &&Text| t.cut || t.rect.right() > t.clip.right() + 1.;
            let lost = all.iter().filter(out).map(|t| t.text.clone());
            lost.collect::<Vec<_>>()
        };
        let (es, en) = (lost(&es), lost(&en));
        assert!(
            en.len() <= es.len(),
            "{state}: no cabe {en:?}, en español {es:?}"
        );
    }
    struct Silent;
    impl crate::playback::Backend for Silent {
        fn clock(&self) -> Result<(f64, bool)> {
            Ok((30., true))
        }
        fn controls(&self, _: usize, _: f32) {}
        fn hold_b(&self) {}
        fn replace(
            &mut self,
            _: usize,
            _: &std::path::Path,
            _: Option<&Track>,
            _: f64,
        ) -> Result<()> {
            Ok(())
        }
    }
    // Todo el audio ya leído, para que la prueba no llame a ffmpeg.
    pub fn opened(names: [&str; 2]) -> App {
        let mut app = App::default();
        app.look.settings.lang = lang::current();
        app.play.factory = |_| Ok(Box::new(Silent));
        let block = Arc::new(Block {
            pcm: vec![0; 80000].into(),
            spec: vec![[0; 128]; 1000].into(),
        });
        for (slot, name) in app.slots.iter_mut().zip(names) {
            slot.path = name.into();
            slot.info.duration = 300.;
            slot.info.tracks.push(Track::default());
            slot.info.subs.push(Default::default());
            let mut audio = Audio::empty(0., 300.);
            audio
                .blocks
                .iter_mut()
                .for_each(|b| *b = Some(block.clone()));
            slot.pyramids = audio.blocks.iter().map(|_| None).collect();
            slot.audio = Some(Arc::new(audio));
        }
        app
    }
    fn draw(app: &mut App, size: Vec2, pointer: Option<Pos2>) -> Vec<Text> {
        let ctx = Context::default();
        theme::install(&ctx, app.look.settings.dark);
        let mut all = vec![];
        for _ in 0..4 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events: pointer.map(EventInput::PointerMoved).into_iter().collect(),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.body(ui));
            out.textures_delta.clear();
            all = texts(&out);
        }
        all
    }
    pub fn still(all: &[Text], size: Vec2, state: &str) -> Vec<(&'static str, Rect)> {
        let screen = Rect::from_min_size(Pos2::ZERO, size);
        let mut found = vec![];
        for names in STILL {
            let name = names[lang::current() as usize];
            let count = found.len();
            for t in all.iter().filter(|t| t.text == name) {
                assert!(!t.cut, "{state}: «{name}» cortado");
                assert!(
                    screen.contains_rect(t.rect) && t.clip.expand(1.).contains_rect(t.rect),
                    "{state}: «{name}» fuera de lugar {:?} {:?}",
                    t.rect,
                    t.clip
                );
                found.push((names[0], t.rect));
            }
            let want = if names[0] == "Abrir…" { 2 } else { 1 };
            assert_eq!(found.len() - count, want, "{state}: «{name}»");
        }
        let mut toggle = all
            .iter()
            .filter(|t| THEME.as_flattened().contains(&t.text.as_str()));
        let t = toggle.next().expect("falta el botón del tema");
        assert!(toggle.next().is_none() && !t.cut, "{state}");
        assert!(screen.contains_rect(t.rect) && t.clip.expand(1.).contains_rect(t.rect));
        found.push(("tema", t.rect));
        // Lo demás puede ir recortado, pero nada visible queda fuera de la ventana.
        for t in all {
            // egui lo escribe en pantalla si dos controles comparten identificador.
            assert!(!t.text.contains("widget ID"), "{state}: {}", t.text);
            let seen = t.rect.intersect(t.clip);
            assert!(!seen.is_positive() || screen.contains_rect(seen), "{state}");
        }
        found
    }
    type State = (&'static str, fn(&mut App));
    fn states() -> [State; 24] {
        fn points(app: &mut App, n: usize) {
            app.points = (0..n)
                .map(|i| (10. + 20. * i as f64, 500., Some(0.9)))
                .collect();
        }
        [
            ("offset negativo", |a| a.offset = -1350.),
            ("offset largo", |a| a.offset = 123456.789),
            ("offset muy largo", |a| a.offset = -300000.123),
            ("1 punto", |a| points(a, 1)),
            ("3 puntos", |a| points(a, 3)),
            ("12 puntos", |a| points(a, 12)),
            ("mensaje", |a| {
                a.message = long(say!("Sin coincidencia clara ", "No clear match "), 20)
            }),
            ("dos mensajes", |a| {
                a.message = long(say!("Sin coincidencia clara ", "No clear match "), 20);
                a.play.error = long(say!("No se pudo reproducir ", "Could not play "), 20);
            }),
            ("confianza", |a| a.confidence = Some(0.873)),
            ("recuperada", |a| {
                a.recall.notice = Some(say!(
                    "Se recuperó la medición anterior: -123456.79 ms y 12 puntos",
                    "Previous measurement restored: -123456.79 ms and 12 points"
                ))
            }),
            ("onda", |a| a.view.mode = Mode::Wave),
            ("transitorios", |a| a.view.mode = Mode::Flux),
            ("superponer", |a| {
                a.view = View {
                    mode: Mode::Wave,
                    linear: true,
                    overlay: true,
                }
            }),
            ("vista amplia", |a| a.fit()),
            ("analizando", |a| {
                a.slots[0].all = true;
                a.slots[1].error = long(say!("ffmpeg falló: ", "ffmpeg failed: "), 20);
            }),
            ("falla al analizar", |a| {
                a.slots[0].all = true;
                a.slots[0].error = long(say!("ffmpeg falló: ", "ffmpeg failed: "), 20);
            }),
            ("no se pudo abrir", |a| {
                a.slots[1] = Slot::default();
                a.slots[1].path = "b.mkv".into();
                a.slots[1].error = long(say!("No es un MKV ", "Not an MKV "), 30);
            }),
            ("reproduciendo", |a| {
                a.play.backend = Some(Box::new(Silent));
                a.play.loading = true;
            }),
            ("repitiendo", |a| {
                a.play.backend = Some(Box::new(Silent));
                a.play.looping = Some(30.);
            }),
            ("alineando", |a| {
                let (tx, rx) = mpsc::channel();
                std::mem::forget(tx);
                a.pending = Some((30., rx));
            }),
            ("cortes", |a| {
                a.comparison.cuts = Some(long(say!("El offset cambia ", "The offset changes "), 40))
            }),
            ("historial", |a| {
                a.history.commit(20.);
                a.history.jump(20., true);
            }),
            ("subtítulo contra voz", |a| a.slots[1].sub = Some(0)),
            ("subtítulo contra subtítulo", |a| {
                a.slots.iter_mut().for_each(|s| s.sub = Some(0))
            }),
        ]
    }
    fn long(text: Say, n: usize) -> Say {
        Say::of(|| text.repeat(n))
    }
    #[test]
    fn nada_se_mueve() {
        for lang in Lang::ALL {
            lang::with(lang, nada_se_mueve_en);
        }
    }
    fn nada_se_mueve_en() {
        let states = states();
        for (size, dark) in SCREENS {
            let names = ["a.mkv", "b.mkv"];
            let opened = |names| {
                let mut app = opened(names);
                app.look.settings.dark = dark;
                app
            };
            let mut app = opened(names);
            let all = draw(&mut app, size, None);
            let base = still(&all, size, "inicio");
            // Con el otro tema nada se mueve: solo cambia el texto del botón.
            assert!(
                all.iter()
                    .any(|t| t.text == THEME[usize::from(dark)][lang::current() as usize])
            );
            app.look.settings.dark = !dark;
            let mut other = still(&draw(&mut app, size, None), size, "otro tema");
            let (here, there) = (base.last().unwrap().1, other.pop().unwrap().1);
            assert!((here.center() - there.center()).length() < 1.);
            assert_eq!(other, base[..base.len() - 1]);
            let place = |all: &[Text], name: &str| {
                let found = all.iter().find(|t| t.text == name);
                found.unwrap_or_else(|| panic!("falta {name}")).rect
            };
            let play = place(&all, t!("Reproducir", "Play")).center();
            let sweep = place(&all, t!("Medir toda la película", "Measure whole movie")).left();
            for (state, change) in states {
                let mut app = opened(names);
                change(&mut app);
                let all = draw(&mut app, size, None);
                assert_eq!(still(&all, size, state), base, "{state} {size:?}");
                // El estado simulado se tiene que estar viendo.
                let shown = match state {
                    "confianza" => t!("Confianza 87.3 %", "Confidence 87.3%"),
                    "reproduciendo" => t!("Cargando…", "Loading…"),
                    "alineando" => t!("Alineando…", "Aligning…"),
                    "analizando" => t!("Reintentar", "Retry"),
                    "recuperada" => t!("Descartar", "Discard"),
                    "3 puntos" => "+500.000 ms",
                    _ => t!("Vista", "View"),
                };
                place(&all, shown);
                if state == "falla al analizar" {
                    let (retry, cancel) = (
                        place(&all, t!("Reintentar", "Retry")),
                        place(&all, t!("Cancelar", "Cancel")),
                    );
                    assert!(retry.right() < cancel.left());
                }
                if app.play.backend.is_some() {
                    let pause = place(&all, t!("Pausa", "Pause")).center();
                    assert!((pause - play).length() < 1., "{state}");
                }
            }
            let mut app = opened(names);
            let _job = sweep::tests::measuring(&mut app);
            let all = draw(&mut app, size, None);
            assert_eq!(still(&all, size, "midiendo"), base);
            let bar = place(
                &all,
                t!(
                    "Midiendo la película · 0 puntos",
                    "Measuring movie · 0 points"
                ),
            );
            let cancel = place(&all, t!("Cancelar", "Cancel"));
            assert!(bar.left() >= sweep - 8. && bar.left() < cancel.left());
            assert!(cancel.right() < place(&all, t!("« 1 fot.", "« 1 frame")).left());

            // El puntero sobre los carriles, con y sin nada abierto.
            let mut app = opened(names);
            draw(&mut app, size, None);
            let pointer = app.lanes[1].center() + vec2(90., 0.);
            let all = draw(&mut app, size, Some(pointer));
            assert_eq!(still(&all, size, "puntero"), base);
            let mut app = App::default();
            app.look.settings.dark = dark;
            let all = draw(&mut app, size, None);
            assert_eq!(still(&all, size, "vacío"), base);
        }
    }
    #[test]
    fn todo_traducido() {
        let names = ["a.mkv", "b.mkv"];
        for size in [vec2(1100., 680.), vec2(1540., 820.)] {
            for (state, change) in states() {
                translated(state, || {
                    let mut app = opened(names);
                    change(&mut app);
                    draw(&mut app, size, None)
                });
            }
            translated("vacío", || {
                let mut app = App::default();
                app.look.settings.lang = lang::current();
                draw(&mut app, size, None)
            });
            translated("midiendo", || {
                let mut app = opened(names);
                let _job = sweep::tests::measuring(&mut app);
                draw(&mut app, size, None)
            });
            // Los veredictos según los puntos.
            for points in [
                &[(10., 500., 0.05), (90., 500., 0.05)][..],
                &[(10., 500., 0.9), (290., 900., 0.05)],
                &[(30., 928.8, 0.9), (150., 5843.9, 0.9), (270., 10758.9, 0.9)],
                &[(20., 2000., 0.9), (280., 5000., 0.9)],
                &[(10., 500., 0.9), (290., 600., 0.9)],
            ] {
                for subs in [false, true] {
                    translated("veredicto", || {
                        let mut app = opened(names);
                        app.points = points.iter().map(|p| (p.0, p.1, Some(p.2))).collect();
                        app.slots.iter_mut().for_each(|s| s.sub = subs.then_some(0));
                        app.cuts.recover(&app.points, None);
                        draw(&mut app, size, None)
                    });
                }
            }
        }
    }
    #[test]
    fn la_fila_de_un_punto_cabe() {
        for lang in Lang::ALL {
            lang::with(lang, || {
                let mut app = opened(["a.mkv", "b.mkv"]);
                app.points = vec![(10., -300000.123, Some(1.))];
                let all = draw(&mut app, vec2(1100., 680.), None);
                for name in [
                    "-300000.123 ms",
                    t!("Confianza 100.0 %", "Confidence 100.0%"),
                    t!("Ir a", "Go to"),
                    t!("Borrar", "Delete"),
                ] {
                    let t = all.iter().find(|t| t.text == name).unwrap();
                    assert!(t.clip.contains_rect(t.rect), "{name} {} {}", t.rect, t.clip);
                }
            });
        }
    }
    // Con el panel de video en su ancho mínimo.
    #[test]
    fn el_pie_cabe_en_el_panel_angosto() {
        for lang in Lang::ALL {
            lang::with(lang, || {
                let mut app = opened(["a.mkv", "b.mkv"]);
                app.look.settings.lang = lang;
                let all = draw(&mut app, vec2(1080., 680.), None);
                let at = |name: &str| {
                    let t = all.iter().find(|t| t.text == name).unwrap();
                    assert!(!t.cut && t.clip.expand(1.).contains_rect(t.rect), "{name}");
                    t.rect
                };
                let (choice, link) = (at(lang.name()), at("GitHub"));
                let version = at(theme::VERSION);
                // Entre los dos y sin tocar el selector, que mide más que su texto.
                let picker = 1080. - 220. + 8. + theme::WIDTH;
                assert!(picker < version.left() && version.right() < link.left());
                assert!(choice.left() > 1080. - 220. && choice.right() + 30. < link.left());
                assert!(at("Video A").right() < at(t!("Modo oscuro", "Dark mode")).left());
            });
        }
    }
    #[test]
    fn filas_alineadas_y_simetricas() {
        for lang in Lang::ALL {
            lang::with(lang, filas_alineadas_y_simetricas_en);
        }
    }
    fn filas_alineadas_y_simetricas_en() {
        for (size, dark) in SCREENS {
            let long = "Una película con un nombre larguísimo ".repeat(6) + ".mkv";
            let mut app = opened(["a.mkv", &long]);
            app.look.settings.dark = dark;
            let all = draw(&mut app, size, None);
            let left = |name: &str| {
                let found = all.iter().filter(|t| t.text == name);
                found.map(|t| t.rect.left()).collect::<Vec<_>>()
            };
            let track = label(&Track::default());
            let end = timestamp(300.);
            assert_eq!(left("a.mkv"), left(&long));
            assert!(all.iter().any(|t| t.text == long && t.cut));
            for name in [t!("Abrir…", "Open…"), &track, &end] {
                let x = left(name);
                assert_eq!((x.len(), x[0]), (2, x[1]), "{name}");
            }
            // El offset está al centro de sus botones.
            let at = |name: &str| {
                let t = all.iter().find(|t| t.text == name).unwrap();
                t.rect.center().x
            };
            // El número y « ms» se dibujan aparte. El otro 0 es el botón que lo borra.
            let zeros = left("0");
            assert_eq!(zeros.len(), 2);
            let value = (zeros[1] + left(" ms")[0]) / 2.;
            let half = all.iter().find(|t| t.text == " ms").unwrap().rect.width() / 2.;
            let value = value + half;
            // Y bajo la línea central de los carriles.
            assert!((value - app.lanes[0].center().x).abs() < 1.5, "{value}");
            for name in ["1", "10", "100", t!("1 fot.", "1 fr.")] {
                let (a, b) = (at(&format!("−{name}")), at(&format!("+{name}")));
                assert!((a + b - 2. * value).abs() < 1.5, "{name} {a} {value} {b}");
            }
            // El botón del tema va en la línea del título y el link al pie, ambos hasta el
            // mismo margen: el del panel, de 8 px.
            let rect = |name: &str| all.iter().find(|t| t.text == name).unwrap().rect;
            let (title, link) = (rect("Video A"), rect("GitHub"));
            let toggle = rect(THEME[usize::from(dark)][lang::current() as usize]).center();
            assert!(
                (toggle.y - title.center().y).abs() < 1.5,
                "{toggle} {title}"
            );
            let right = toggle.x + theme::WIDTH / 2.;
            assert!((link.right() - right).abs() < 1.5, "{link} {right}");
            assert!((size.x - link.right() - 8.).abs() < 1.5, "{link}");
            assert!(size.y - link.bottom() < 8., "{link}");
        }
    }
    #[test]
    fn el_video_reserva_su_lugar() {
        let video = |w, h, sar| crate::probe::Video {
            index: 0,
            ordinal: 0,
            codec: "h264".into(),
            width: w,
            height: h,
            sample_aspect_ratio: sar,
            r_frame_rate: (24, 1),
            color_transfer: String::new(),
            start_time: 0.,
        };
        let ctx = Context::default();
        let mut seen = vec![];
        // Con y sin imagen, y con o sin aviso, ocupa lo mismo.
        let v = video(720, 576, (16, 15));
        let image = Some((TextureId::default(), 10.));
        for (image, note) in [(None, "Cargando…"), (image, ""), (image, "Cargando…")] {
            let mut size = Vec2::ZERO;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400., 800.))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let r = picture(ui, Some(&v), image, true, note);
                assert_eq!(r.is_some(), image.is_some());
                if let Some(r) = r {
                    assert!((r.aspect_ratio() - 4. / 3.).abs() < 0.01);
                }
                size = ui.min_rect().size();
            });
            out.textures_delta.clear();
            seen.push(size);
        }
        assert!(seen.iter().all(|s| *s == seen[0]), "{seen:?}");
    }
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
