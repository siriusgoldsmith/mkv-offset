use super::*;
use crate::{
    lang::{Say, say, t, tf},
    probe::Sub,
    subs::{self, Cue, Measure},
};
use std::{path::Path, sync::atomic::Ordering::Relaxed};

pub(super) fn extensions(i: usize) -> &'static [&'static str] {
    if i == 0 {
        &["mkv", "mka", "mks"]
    } else {
        &[
            "mkv", "mka", "mks", "srt", "ass", "ssa", "vtt", "sup", "idx",
        ]
    }
}
pub(super) fn accepts(i: usize, path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| extensions(i).iter().any(|x| e.eq_ignore_ascii_case(x)))
}
fn sub_label(s: &Sub) -> String {
    let mut parts = vec![format!("TID {}", s.tid)];
    for v in [s.language.trim(), s.codec.trim()] {
        if !v.is_empty() {
            parts.push(v.to_owned());
        }
    }
    if let Some(n) = s.count {
        let lines = if n == 1 { "line" } else { "lines" };
        parts.push(tf!("{n} líneas", "{n} {lines}"));
    }
    if !s.title.trim().is_empty() {
        parts.push(tf!("«{}»", "\"{}\"", s.title.trim()));
    }
    let mut text = parts.join(" · ");
    if s.forced {
        text.push_str(t!(" (forzados)", " (forced)"));
    } else if s.default {
        text.push_str(t!(" (predeterminada)", " (default)"));
    }
    text
}
fn best(subs: &[Sub], lang: &str) -> Option<usize> {
    subs.iter()
        .enumerate()
        .filter(|(_, s)| {
            !s.forced
                && !s
                    .title
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| w.eq_ignore_ascii_case("sdh") || w.eq_ignore_ascii_case("cc"))
        })
        .min_by_key(|(_, s)| {
            lang.is_empty() || lang == "und" || !s.language.eq_ignore_ascii_case(lang)
        })
        .map(|(i, _)| i)
}

pub(super) struct Job<T> {
    progress: Arc<Progress>,
    pub(super) rx: Receiver<Result<T>>,
}
impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.progress.stop();
    }
}
impl<T> Job<T> {
    pub(super) fn new() -> (Self, mpsc::Sender<Result<T>>, Arc<Progress>) {
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        (
            Self {
                progress: progress.clone(),
                rx,
            },
            tx,
            progress,
        )
    }
    fn show(&self, ui: &mut Ui, name: &str) {
        let n = self.progress.percent.load(Relaxed).min(100);
        let part = ProgressBar::new(n as f32 / 100.).animate(true);
        bar(ui, part, 145., &tf!("{name} {n} %", "{name} {n}%"));
    }
}

// Los finales no están ordenados. El máximo por subárbol permite saltar líneas
// ya terminadas y agrupar inicios en un píxel sin visitar cada hoja.
#[derive(Default)]
struct Index(Vec<f64>);
impl Index {
    fn new(c: &Cues) -> Self {
        let n = c.list.len().next_power_of_two();
        let mut tree = vec![f64::NEG_INFINITY; n * 2];
        for (dst, line) in tree[n..].iter_mut().zip(&c.list) {
            *dst = line.end;
        }
        for i in (1..n).rev() {
            tree[i] = tree[2 * i].max(tree[2 * i + 1]);
        }
        debug_assert!(c.list.is_empty() || c.end() == tree[1]);
        Self(tree)
    }
    fn visible(
        &self,
        c: &Cues,
        left: f64,
        right: f64,
        scale: f64,
        mut emit: impl FnMut(usize, f64),
    ) {
        let stop = c.list.partition_point(|l| l.start < right);
        let mut stack = vec![(1, 0, self.0.len() / 2)];
        let mut group: Option<(usize, f64, f64)> = None;
        while let Some((node, a, b)) = stack.pop() {
            if a >= stop || b == 0 || self.0[node] <= left {
                continue;
            }
            let pixel = |i: usize| ((c.list[i].start - left) * scale).floor();
            if b - a > 1 && (b > stop || scale == 0. || pixel(a) != pixel(b - 1)) {
                let mid = (a + b) / 2;
                stack.push((2 * node + 1, mid, b));
                stack.push((2 * node, a, mid));
                continue;
            }
            if let Some((i, end, x)) = group {
                if scale > 0. && x == pixel(a) {
                    group = Some((i, end.max(self.0[node]), x));
                    continue;
                }
                emit(i, end);
            }
            group = Some((a, self.0[node], pixel(a)));
        }
        if let Some((i, end, _)) = group {
            emit(i, end);
        }
    }
}
#[derive(Default)]
pub(super) struct Captions {
    job: Option<Job<(Arc<Cues>, Index)>>,
    index: Index,
    error: Say,
}
impl Captions {
    pub(super) fn loading(&self) -> bool {
        self.job.is_some()
    }
    pub(super) fn failed(&self) -> bool {
        !self.loading() && !self.error.is_empty()
    }
}
impl Slot {
    pub(super) fn duration(&self) -> f64 {
        self.info
            .duration
            .max(self.audio.as_ref().map_or(0., |a| a.end()))
            .max(self.captions.index.0.get(1).copied().unwrap_or(0.))
    }
    pub(super) fn select_sub(&mut self, k: Option<usize>) {
        self.sub = k;
        self.cues = None;
        self.captions = Captions::default();
        let Some(k) = k else { return };
        let sub = self.info.subs[k].clone();
        let path = self.path.clone();
        let (job, tx, p) = Job::new();
        self.captions.job = Some(job);
        thread::spawn(move || {
            if let Err(e) = subs::load(&path, &sub, &p, &mut |c| {
                let index = Index::new(&c);
                let _ = tx.send(Ok((Arc::new(c), index)));
            }) {
                let _ = tx.send(Err(e));
            }
        });
    }
    pub(super) fn poll_cues(&mut self) -> bool {
        let first = self.cues.is_none();
        while let Some(job) = &self.captions.job {
            match job.rx.try_recv() {
                Ok(Ok((c, index))) => {
                    self.cues = Some(c);
                    self.captions.index = index;
                }
                Ok(Err(e)) => self.captions.error = Say::of(|| format!("{e}")),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => self.captions.job = None,
            }
        }
        first && self.cues.is_some()
    }
    pub(super) fn track_picker(&mut self, ui: &mut Ui, i: usize, compare: bool) -> Option<usize> {
        let mut sub = self.sub;
        let mut index = self.index;
        let mixed = i == 1 && !self.info.subs.is_empty();
        let audio = self.info.tracks.get(index).map(label);
        let selected = if mixed {
            sub.map(|k| sub_label(&self.info.subs[k])).or(audio)
        } else {
            audio
        };
        // «Comparar con» comparte la celda, mitad y mitad.
        let both = i == 0 && compare && !self.info.subs.is_empty();
        let gap = ui.spacing().item_spacing.x;
        let width = if both {
            (ui.available_width() - gap) / 2.
        } else {
            ui.available_width()
        };
        let combo =
            |ui: &mut Ui, salt: &str, text: &str, tip: &str, add: &mut dyn FnMut(&mut Ui)| {
                cell(ui, width, |ui| {
                    ComboBox::from_id_salt((salt, i))
                        .selected_text(text)
                        .width(width)
                        .truncate()
                        .show_ui(ui, add)
                        .response
                        .on_hover_text(tip)
                });
            };
        if let Some(text) = selected {
            combo(ui, "pista", &text, &text, &mut |ui| {
                if mixed && !self.info.tracks.is_empty() {
                    ui.strong("Audio");
                }
                for t in &self.info.tracks {
                    if ui
                        .selectable_label((!mixed || sub.is_none()) && index == t.index, label(t))
                        .clicked()
                    {
                        index = t.index;
                        if mixed {
                            sub = None;
                        }
                    }
                }
                if mixed {
                    ui.separator();
                    ui.strong(t!("Subtítulos", "Subtitles"));
                    choices(ui, &self.info.subs, &mut sub);
                }
            });
        } else if both {
            cell(ui, width, |ui| ui.weak(t!("Sin audio", "No audio")));
        }
        if both {
            let voice = t!("Audio de A (voz)", "A audio (voice)");
            let now = sub.map_or_else(|| voice.to_owned(), |k| sub_label(&self.info.subs[k]));
            let tip = tf!("Comparar con: {now}", "Compare with: {now}");
            combo(
                ui,
                "comparar",
                &tf!("con {now}", "with {now}"),
                &tip,
                &mut |ui| {
                    ui.add_enabled_ui(!self.info.tracks.is_empty(), |ui| {
                        ui.selectable_value(&mut sub, None, voice);
                    });
                    choices(ui, &self.info.subs, &mut sub);
                },
            );
        }
        if i == 1 && self.sub.is_some() && sub.is_none() {
            if index != self.index || self.audio.is_none() {
                self.restore_audio(index);
            } else {
                self.select_sub(None);
            }
        } else if index != self.index {
            return Some(index);
        } else if self.sub != sub {
            self.select_sub(sub);
        }
        None
    }
    pub(super) fn caption_state(&mut self, ui: &mut Ui) {
        if let Some(j) = &self.captions.job {
            j.show(ui, t!("Subtítulos", "Subtitles"));
            return;
        }
        let retry = ui
            .button(t!("Reintentar", "Retry"))
            .on_hover_text(t!("Reintentar subtítulos", "Retry subtitles"))
            .clicked();
        let error = RichText::new(&*self.captions.error);
        let color = palette(ui).error;
        brief(ui, error.color(color));
        if retry {
            self.select_sub(self.sub);
        }
    }
    pub(super) fn restore_audio(&mut self, index: usize) {
        self.progress.stop();
        self.job = None;
        self.active = None;
        self.manual = None;
        self.select_sub(None);
        self.index = index;
        self.error.clear();
        self.texture = None;
        self.contour = None;
        let t = &self.info.tracks[index];
        let a = Audio::empty(t.start, t.end.unwrap_or(self.info.duration));
        if a.len == 0 {
            self.error = say!("Duración de audio desconocida", "Unknown audio duration");
            self.audio = None;
            return;
        }
        self.pyramids = (0..a.blocks.len()).map(|_| None).collect();
        self.audio = Some(Arc::new(a));
    }
    fn active_text(&self, t: f64, times: bool) -> String {
        let Some(c) = &self.cues else {
            return String::new();
        };
        let mut lines = Vec::new();
        let mut add = |l: &Cue| {
            if times {
                lines.push(format!("{} – {}", timestamp(l.start), timestamp(l.end)));
            }
            if !c.image && !l.text.is_empty() {
                lines.push(l.text.clone());
            }
        };
        if c.list.len() < 32 {
            c.at(t).for_each(add);
        } else {
            self.captions
                .index
                .visible(c, t, t.next_up(), 0., |i, _| add(&c.list[i]));
        }
        lines.join("\n")
    }
    pub(super) fn subtitle(&self, ui: &Ui, r: Rect, t: f64) {
        let text = self.active_text(t, false);
        if text.is_empty() {
            return;
        }
        let p = ui.painter_at(r);
        let mut job = eframe::egui::text::LayoutJob::simple(
            text,
            FontId::proportional((r.width() / 23.).clamp(14., 32.)),
            Color32::WHITE,
            r.width() * 0.92,
        );
        job.halign = Align::Center;
        let g = p.layout_job(job);
        let pos = pos2(r.center().x, r.bottom() - g.size().y - r.height() * 0.06);
        for dx in -1..=1 {
            for dy in -1..=1 {
                if dx != 0 || dy != 0 {
                    p.galley_with_override_text_color(
                        pos + vec2(dx as f32, dy as f32) * 1.5,
                        g.clone(),
                        Color32::BLACK,
                    );
                }
            }
        }
        p.galley(pos, g, Color32::WHITE);
    }
    fn blocks(&self, ui: &mut Ui, r: Rect, left: f64, span: f64, side: usize, overlay: bool) {
        let Some(c) = &self.cues else { return };
        let look = palette(ui);
        let color = look.side(side);
        let p = ui.painter_at(r);
        let scale = r.width() as f64 / span;
        let density = ui.ctx().pixels_per_point();
        let x = |t: f64| r.left() + ((t - left) * scale) as f32;
        self.captions
            .index
            .visible(c, left, left + span, scale * density as f64, |i, end| {
                let l = &c.list[i];
                let a = x(l.start);
                let b = x(end).max(a + 1. / density);
                let rect = Rect::from_x_y_ranges(a..=b, r.y_range()).intersect(r);
                p.rect_filled(
                    rect,
                    0.,
                    color.gamma_multiply(if overlay { 0.17 } else { look.block }),
                );
                if overlay {
                    return;
                }
                for edge in [a, b] {
                    p.vline(edge, r.y_range(), (1. / density, color));
                }
                if rect.width() > 24. && !c.image && !l.text.is_empty() {
                    p.with_clip_rect(rect.shrink(2.)).text(
                        rect.left_center() + vec2(4., 0.),
                        Align2::LEFT_CENTER,
                        l.text.replace('\n', " "),
                        FontId::proportional(14.),
                        look.on_main,
                    );
                }
            });
        if !overlay
            && let Some(pos) = ui
                .input(|i| i.pointer.hover_pos())
                .filter(|p| r.contains(*p))
        {
            let text = self.active_text(left + (pos.x - r.left()) as f64 / scale, true);
            if !text.is_empty() {
                Tooltip::always_open(
                    ui.ctx().clone(),
                    ui.layer_id(),
                    ui.scope_id().with("línea"),
                    PopupAnchor::Pointer,
                )
                .show(|ui| {
                    ui.label(text);
                });
            }
        }
    }
}
fn choices(ui: &mut Ui, subs: &[Sub], selected: &mut Option<usize>) {
    for (k, s) in subs.iter().enumerate() {
        let tip = if s.image() {
            t!("Imagen", "Image")
        } else {
            t!("Texto", "Text")
        };
        ui.selectable_value(selected, Some(k), sub_label(s))
            .on_hover_text(tf!(
                "Subtítulo {} · {tip}",
                "Subtitle {} · {tip}",
                s.index + 1
            ));
    }
}

pub(super) struct Comparison {
    job: Option<Job<Measure>>,
    pub(super) window: f64,
    pub(super) range: f64,
    pub(super) cuts: Option<Say>,
}
impl Default for Comparison {
    fn default() -> Self {
        Self {
            job: None,
            window: 600.,
            range: 60.,
            cuts: None,
        }
    }
}
impl Comparison {
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }
}
impl App {
    pub(super) fn sub_mode(&self) -> bool {
        self.slots[1].sub.is_some()
    }
    pub(super) fn clear_comparison(&mut self) {
        self.comparison.job = None;
        self.comparison.cuts = None;
        self.slots[0].select_sub(None);
    }
    pub(super) fn default_comparison(&mut self) {
        let [a, b] = &mut self.slots;
        let sub = b
            .sub
            .and_then(|i| best(&a.info.subs, &b.info.subs[i].language));
        if a.sub != sub {
            a.select_sub(sub);
        }
    }
    pub(super) fn selection_changed(&mut self, i: usize) {
        self.comparison.job = None;
        self.cuts.stop();
        // Es el mismo archivo: los puntos ya medidos (y su razón PAL) siguen valiendo.
        if self.comparison.cuts.take().is_some() {
            self.points.clear();
        }
        self.message.clear();
        self.confidence = None;
        self.pending = None;
        self.preparing = None;
        if i == 1 {
            self.play.stop();
            let b = &mut self.slots[1];
            if b.sub.is_some() {
                b.progress.stop();
                b.active = None;
                b.job = None;
                b.manual = None;
                b.all = false;
            }
            self.default_comparison();
        }
    }
    pub(super) fn draw_captions(&self, ui: &mut Ui, lanes: [Rect; 2], left: f64) {
        let [a, b] = &self.slots;
        let mut band = lanes[0];
        let local = left - self.offset / 1000.;
        if self.view.overlay {
            b.blocks(ui, band, local, self.span, 1, true);
        }
        band.set_top(band.bottom() - band.height() * 0.28);
        a.blocks(ui, band, left, self.span, 0, false);
        b.blocks(ui, lanes[1], local, self.span, 1, false);
    }
    pub(super) fn can_mark(&self) -> bool {
        if self.sub_mode() {
            self.slots[1].cues.is_some() && !self.comparison.busy()
        } else {
            self.ready() && self.pending.is_none() && self.preparing.is_none()
        }
    }
    pub(super) fn can_align(&self) -> bool {
        let a = &self.slots[0];
        let ready = match (self.sub_mode(), a.sub) {
            (false, _) => true,
            (true, None) => a.info.tracks.get(a.index).is_some(),
            (true, Some(_)) => a.cues.is_some(),
        };
        ready && self.can_mark()
    }
    /// Final de la fila de medición cuando B es un subtítulo.
    pub(super) fn comparison_state(&mut self, ui: &mut Ui) {
        if let Some(job) = &self.comparison.job {
            job.show(ui, t!("Alineando", "Aligning"));
            if ui.button(t!("Cancelar", "Cancel")).clicked() {
                self.comparison.job = None;
            }
        } else if self.slots[0].sub.is_none() {
            let note = t!(
                "contra la voz, la precisión es de ~±150 ms: afina a oído o compara con un subtítulo de A",
                "against the voice, accuracy is ~±150 ms: fine-tune by ear or compare with a subtitle from A"
            );
            brief(ui, RichText::new(note).small());
        }
    }
    pub(super) fn start_measure(&mut self) {
        let [a, b] = &self.slots;
        let cues = b.cues.clone().unwrap();
        let reference = a.cues.clone();
        let track = a.info.tracks.get(a.index).cloned();
        let path = a.path.clone();
        let half = self.comparison.window / 2.;
        let end = a.duration();
        let bounds = (
            (self.center - half).max(0.),
            if end > 0. {
                (self.center + half).min(end)
            } else {
                self.center + half
            },
        );
        let (range, offset) = (self.comparison.range, self.offset / 1000.);
        let (job, tx, p) = Job::new();
        self.comparison.job = Some(job);
        self.message.clear();
        thread::spawn(move || {
            let measure = || -> Result<Measure> {
                if let Some(a) = reference {
                    return subs::align(&a, &cues);
                }
                anyhow::ensure!(
                    bounds.1 > bounds.0,
                    say!(
                        "Centro A fuera de la pista",
                        "Center A is outside the track"
                    )
                );
                let speech = subs::speech(&path, &track.unwrap(), bounds, &p)?;
                anyhow::ensure!(
                    !p.cancel.load(Relaxed),
                    say!("Medición cancelada", "Measurement cancelled")
                );
                anyhow::ensure!(
                    speech.start.is_finite() && speech.hz > 0. && !speech.level.is_empty(),
                    say!("Sin datos de voz", "No voice data")
                );
                subs::align_speech(&speech, &cues, range, offset)
            };
            let _ = tx.send(measure());
        });
    }
    pub(super) fn poll_measure(&mut self) {
        let Some(job) = &self.comparison.job else {
            return;
        };
        let result = match job.rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(anyhow::anyhow!(say!(
                "Medición interrumpida",
                "Measurement interrupted"
            ))),
            Ok(r) => r,
        };
        self.comparison.job = None;
        match result {
            Ok(m) => self.apply_measure(&m),
            Err(e) => self.message = Say::of(|| format!("{e}")),
        }
    }
    fn apply_measure(&mut self, m: &Measure) {
        // Medido con 25 pares reales: los correctos dan ≥ 0,28 y los que no se corresponden ≤ 0,11.
        if m.confidence < 0.2 {
            self.message = say!(
                "Sin coincidencia clara: el offset no cambió. Usa una pista completa (no forzada) o más ventana",
                "No clear match: offset unchanged. Use a full track (not forced) or a larger window"
            );
            return;
        }
        self.history.commit(self.offset);
        self.offset = m.offset_at(self.center);
        self.history.commit(self.offset);
        self.confidence = Some(m.confidence);
        self.message = if m.confidence < 0.35 {
            say!(
                "Confianza baja: comprueba a ojo",
                "Low confidence: check by eye"
            )
        } else {
            Say::default()
        };
        if self.comparison.cuts.take().is_some() {
            self.points.clear();
        }
        if m.segments.len() > 1 {
            self.points = m
                .segments
                .iter()
                .map(|s| ((s.from + s.to) / 2., s.offset_ms, Some(s.confidence)))
                .collect();
            self.comparison.cuts = Some(Say::of(|| crate::cuts::notice(&m.segments).to_string()));
        } else if m.r != 1.
            && let Some(c) = &self.slots[1].cues
            && let (Some(first), Some(last)) = (c.list.first(), c.list.last())
        {
            self.points = [
                first.start,
                if last.start > first.start {
                    last.start
                } else {
                    last.end
                },
            ]
            .map(|t| {
                let a = t * m.r + m.d_ms / 1000.;
                (a, (a - t) * 1000., Some(m.confidence))
            })
            .to_vec();
        } else if self.slots[0].sub.is_some() {
            self.points.clear();
        }
    }
}
/// Entre subtítulos, o contra la voz, el offset local varía unas décimas sin que haya deriva.
pub(super) fn steady(fit: &crate::align::Fit, points: &[(f64, f64, Option<f64>)]) -> bool {
    let (lo, hi) = points
        .iter()
        .fold((f64::MAX, f64::MIN), |(l, h), p| (l.min(p.1), h.max(p.1)));
    fit.suggested_ratio.is_none() && hi - lo < 300.
}
fn commands(path: &str, tid: usize, charset: Option<&str>, d: f64, factor: &str) -> Vec<String> {
    let encoding = charset.map_or_else(String::new, |cs| format!("--sub-charset {tid}:{cs} "));
    let mut out = vec![format!(
        "mkvmerge … {encoding}--sync {tid}:{d:.0}{factor} \"{path}\""
    )];
    if factor.is_empty() {
        out.push(format!("ffmpeg -itsoffset {:.6} -i \"{path}\"", d / 1000.));
    }
    out
}
impl Slot {
    pub(super) fn caption_results(&self, ui: &mut Ui, index: usize, d: f64, factor: &str) {
        let note = if factor.is_empty() {
            t!(
                "Aplica el offset a la pista de subtítulos de B.",
                "Applies the offset to B's subtitle track."
            )
        } else {
            t!(
                "La razón de velocidad ajusta los tiempos del subtítulo de B.",
                "The speed ratio adjusts the timing of B's subtitle."
            )
        };
        let list = commands(
            &self.path.to_string_lossy(),
            self.info.subs[index].tid,
            self.cues.as_ref().and_then(|c| c.charset),
            d,
            factor,
        );
        command_list(ui, note, list);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subs::Segment;
    fn lines(n: usize) -> Cues {
        Cues {
            list: (0..n)
                .map(|i| Cue {
                    start: i as f64,
                    end: i as f64 + 0.8,
                    text: format!("Línea {i}"),
                })
                .collect(),
            ..Default::default()
        }
    }
    fn synthetic() -> App {
        let mut app = App::default();
        for s in &mut app.slots {
            s.info.tracks.push(Track::default());
            s.info.subs.push(Sub::default());
            s.sub = Some(0);
            let c = lines(1000);
            s.captions.index = Index::new(&c);
            s.cues = Some(Arc::new(c));
        }
        app
    }
    #[test]
    fn referencia() {
        let sub = |language: &str, title: &str, forced| Sub {
            language: language.into(),
            title: title.into(),
            forced,
            ..Default::default()
        };
        let tracks = [
            sub("spa", "", true),
            sub("spa", "Latino [SDH]", false),
            sub("spa", "(cc)", false),
            sub("eng", "", false),
            sub("spa", "Acción", false),
        ];
        assert_eq!(best(&tracks, "spa"), Some(4));
        assert_eq!(best(&tracks, "fra"), Some(3));
        assert_eq!(best(&tracks[..3], "spa"), None);
        assert!(accepts(1, Path::new("pista.SRT")));
        assert!(!accepts(0, Path::new("pista.SRT")));
    }
    #[test]
    fn visibles() {
        let mut c = lines(10000);
        c.list[2].end = 9010.;
        let idx = Index::new(&c);
        let mut blocks = vec![];
        idx.visible(&c, 9000.9, 9003., 100., |i, _| blocks.push(i));
        assert_eq!(blocks, [2, 9001, 9002]);
        let start = std::time::Instant::now();
        for _ in 0..100 {
            blocks.clear();
            idx.visible(&c, 0., 10000., 0.125, |i, _| blocks.push(i));
            assert_eq!(blocks.len(), 1250);
        }
        eprintln!(
            "10 000 líneas, {} bloques, 100 consultas en {:?}",
            blocks.len(),
            start.elapsed()
        );
    }
    #[test]
    fn comandos() {
        assert_eq!(
            commands("B.srt", 0, Some("CP1252"), 2500., ""),
            [
                r#"mkvmerge … --sub-charset 0:CP1252 --sync 0:2500 "B.srt""#,
                r#"ffmpeg -itsoffset 2.500000 -i "B.srt""#
            ]
        );
        assert_eq!(
            commands("B.mkv", 17, None, -313., ",25025/24000"),
            [r#"mkvmerge … --sync 17:-313,25025/24000 "B.mkv""#]
        );
    }
    #[test]
    fn medidas() {
        let mut app = synthetic();
        app.offset = -110.;
        let mut m = Measure {
            r: 1.,
            d_ms: 2500.,
            confidence: 0.34,
            segments: vec![],
        };
        app.apply_measure(&m);
        assert_eq!((app.center, app.offset), (30., 2500.));
        assert!(app.message.contains("Confianza baja"));
        app.step_history(true);
        assert_eq!(app.offset, -110.);
        m.confidence = 0.1;
        app.apply_measure(&m);
        assert_eq!(app.offset, -110.);
        assert!(app.message.contains("no cambió"));
        m.confidence = 0.34;
        m.r = 25025. / 24000.;
        m.d_ms = -312.81;
        app.apply_measure(&m);
        assert_eq!(app.offset, m.offset_at(30.));
        let fit = drift_fit(&app.points.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>()).unwrap();
        assert_eq!(fit.fraction(), (25025, 24000));
        assert!((fit.d_ms - m.d_ms).abs() < 1e-7);
        eprintln!(
            "PAL en 30 s: {:+.3} ms, d={:.3} ms, r={:?}",
            app.offset,
            fit.d_ms,
            fit.fraction()
        );
        m.segments = [(0., 450., 2000.), (450., 900., 5000.)]
            .map(|(from, to, offset_ms)| Segment {
                from,
                to,
                offset_ms,
                confidence: 0.9,
            })
            .to_vec();
        app.center = 500.;
        app.apply_measure(&m);
        assert_eq!(app.offset, 5000.);
        assert_eq!(app.points.len(), 2);
        assert!(
            app.comparison
                .cuts
                .unwrap()
                .contains("+2000 ms hasta 00:07:30, +5000 ms después")
        );
    }
    #[test]
    fn cambio_y_cancelacion() {
        let mut app = synthetic();
        app.offset = 2500.;
        app.span = 7.;
        app.history.commit(app.offset);
        let (job, tx, p) = Job::new();
        app.comparison.job = Some(job);
        app.slots[1].select_sub(None);
        app.selection_changed(1);
        assert!(p.cancel.load(Relaxed));
        assert!(tx.send(Err(anyhow::anyhow!("Obsoleto"))).is_err());
        app.points = vec![(10., 2500., None), (600., 2560., None)];
        let fit = drift_fit(&[(10., 2500.), (600., 2560.)]).unwrap();
        assert!(steady(&fit, &app.points));
        app.slots[1].sub = Some(0);
        app.selection_changed(1);
        assert_eq!(app.points.len(), 2);
        assert_eq!((app.offset, app.span, app.center), (2500., 7., 30.));
        app.step_history(true);
        assert_eq!(app.offset, 0.);
    }
    #[test]
    fn carga_progresiva() {
        let mut s = Slot::default();
        let (job, tx, p) = Job::new();
        s.captions.job = Some(job);
        let send = |c: Cues| {
            let idx = Index::new(&c);
            tx.send(Ok((Arc::new(c), idx))).unwrap();
        };
        let mut c = lines(100);
        c.list[10].text.clear();
        send(c);
        assert!(s.poll_cues());
        assert_eq!(s.duration(), 99.8);
        assert!(s.active_text(10.1, false).is_empty());
        send(lines(100));
        assert!(!s.poll_cues());
        assert_eq!(s.active_text(10.1, false), "Línea 10");
        s.select_sub(None);
        assert!(p.cancel.load(Relaxed));
        assert!(s.cues.is_none());
    }
    #[test]
    fn carriles_y_texto() {
        let mut app = synthetic();
        app.offset = 2500.;
        let ctx = Context::default();
        app.view.overlay = true;
        let b = &app.slots[1];
        assert_eq!(
            b.active_text(app.center - app.offset / 1000., false),
            "Línea 27"
        );
        assert_eq!(b.active_text(27.8, false), "");
        for mode in [Mode::Spectrum, Mode::Wave, Mode::Flux] {
            app.view.mode = mode;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                app.slots[0].row(ui, 0, true);
                app.slots[1].row(ui, 1, true);
                let lanes = app.timeline(ui, 300.);
                app.slots[1].subtitle(ui, lanes[0], 27.5);
                app.controls(ui);
                app.results(ui);
            });
            out.textures_delta.clear();
            assert!(!out.shapes.is_empty());
        }
    }
    #[test]
    #[ignore = "Requiere ffprobe y los archivos de ejemplo"]
    fn apertura() {
        for file in ["S_B.mkv", "S_B.ass", "S_B.vtt", "S_cp1252.srt"] {
            let mut app = App::default();
            app.slots[1].open(Path::new("testdata").join(file), None);
            let start = std::time::Instant::now();
            while app.slots[1].job.is_some() {
                app.poll_slot(1);
                assert!(start.elapsed() < Duration::from_secs(15));
                thread::sleep(Duration::from_millis(5));
            }
            let b = &app.slots[1];
            assert!(b.error.is_empty(), "{}", b.error);
            assert!(!b.info.subs.is_empty());
            assert_eq!(b.sub.is_some(), b.info.tracks.is_empty());
            eprintln!(
                "{file}: {} audios, {} subtítulos, selección {:?}",
                b.info.tracks.len(),
                b.info.subs.len(),
                b.sub
            );
        }
    }
    // Abrir, elegir pistas y Auto-alinear con el motor real, como lo hace la ventana.
    #[test]
    #[ignore = "Requiere ffmpeg y generate_subs.py"]
    fn flujo_completo() {
        for (file, voice, want) in [
            ("S_B.mkv", false, 3700.),
            ("S_cp1252.srt", false, 3700.),
            ("S_B.sup", false, 3700.),
            ("S_cp1252.srt", true, 3700.),
            ("S_pal.srt", false, f64::NAN),
            ("S_corte.srt", false, 5000.),
        ] {
            let mut app = App::default();
            app.slots[0].open("testdata/S_A.mkv".into(), None);
            app.slots[1].open(Path::new("testdata").join(file), None);
            let start = std::time::Instant::now();
            let wait = |app: &mut App, done: fn(&App) -> bool| {
                while !done(app) {
                    app.poll_slot(0);
                    app.poll_slot(1);
                    app.poll_measure();
                    assert!(start.elapsed() < Duration::from_secs(60), "{file}");
                    thread::sleep(Duration::from_millis(5));
                }
            };
            wait(&mut app, |a| a.slots.iter().all(|s| s.job.is_none()));
            if app.slots[1].sub.is_none() {
                app.slots[1].select_sub(Some(0));
                app.selection_changed(1);
            }
            assert_eq!(app.slots[0].sub, Some(0));
            if voice {
                app.slots[0].select_sub(None);
                app.selection_changed(0);
            }
            wait(&mut app, |a| {
                a.slots.iter().all(|s| s.sub.is_none() || s.cues.is_some())
            });
            app.center = 600.;
            app.start_measure();
            wait(&mut app, |a| !a.comparison.busy());
            eprintln!(
                "{file} voz={voice}: {:+} ms {:?}",
                app.offset, app.confidence
            );
            if want.is_nan() {
                let fit =
                    drift_fit(&app.points.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>()).unwrap();
                assert_eq!(fit.fraction(), (25025, 24000));
                assert!((fit.d_ms + 7300.).abs() < 25., "{}", fit.d_ms);
            } else {
                let tolerance = if voice { 150. } else { 25. };
                assert!((app.offset - want).abs() < tolerance);
                assert_eq!(app.comparison.cuts.is_some(), file == "S_corte.srt");
            }
        }
    }
}
