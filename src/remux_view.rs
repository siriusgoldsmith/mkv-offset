// «Crear MKV…»: botón del panel de resultados y su ventana.
use super::*;
use crate::{
    lang::{self, Say, say, t, tf},
    remux::{
        self, Added, Entry, Job, Kind, Plan, Source, State,
        judge::{Measured, Verdict, judge, low},
    },
    system::{EXE, extensions, reveal},
};
use std::path::Path;

// Los dos códigos y el nombre en cada idioma de la ventana.
const LANGUAGES: [(&str, &str, [&str; 2]); 13] = [
    ("es-419", "", ["Español latino", "Spanish (Latin America)"]),
    ("es-ES", "", ["Español de España", "Spanish (Spain)"]),
    ("es", "spa", ["Español", "Spanish"]),
    ("en", "eng", ["Inglés", "English"]),
    ("ja", "jpn", ["Japonés", "Japanese"]),
    ("pt-BR", "", ["Portugués de Brasil", "Portuguese (Brazil)"]),
    ("pt", "por", ["Portugués", "Portuguese"]),
    ("fr", "fre", ["Francés", "French"]),
    ("de", "ger", ["Alemán", "German"]),
    ("it", "ita", ["Italiano", "Italian"]),
    ("zh", "chi", ["Chino", "Chinese"]),
    ("ko", "kor", ["Coreano", "Korean"]),
    ("und", "", ["Sin definir", "Undefined"]),
];
fn language(code: &str) -> String {
    LANGUAGES
        .iter()
        .find(|l| code.eq_ignore_ascii_case(l.0) || code.eq_ignore_ascii_case(l.1))
        .map_or_else(
            || code.to_owned(),
            |l| format!("{} ({code})", l.2[lang::current() as usize]),
        )
}
fn valid(code: &str) -> bool {
    !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}
// Idioma, Nombre y Predeterminada. La primera columna, Pista, toma el resto.
const COLUMNS: [f32; 3] = [165., 180., 90.];
/// Fila de las tablas de A y de B: las mismas columnas en las dos, digan lo que digan.
fn cells(ui: &mut Ui, striped: bool, mut add: impl FnMut(&mut Ui, usize)) {
    if striped {
        let size = vec2(ui.available_width(), ROW);
        let rect = Rect::from_min_size(ui.cursor().min, size).expand2(vec2(2., GAP / 2.));
        let color = ui.visuals().faint_bg_color;
        ui.painter().rect_filled(rect, 2., color);
    }
    line(ui, |ui| {
        let fixed = COLUMNS.iter().sum::<f32>() + 3. * ui.spacing().item_spacing.x;
        let first = ui.available_width() - fixed;
        for (i, width) in [first].into_iter().chain(COLUMNS).enumerate() {
            cell(ui, width, |ui| add(ui, i));
        }
    });
}
fn header(ui: &mut Ui) {
    cells(ui, false, |ui, i| {
        let text = [
            t!("Pista", "Track"),
            t!("Idioma", "Language"),
            t!("Nombre", "Name"),
            t!("Predeterminada", "Default"),
        ][i];
        brief(ui, RichText::new(text).small());
    });
}
/// El texto completo al pasar el puntero, si no cabe en `room`.
fn whole(ui: &Ui, r: Response, text: &str, room: f32) -> Response {
    let wrap = Some(TextWrapMode::Extend);
    let g = WidgetText::from(text).into_galley(ui, wrap, f32::INFINITY, TextStyle::Body);
    if g.size().x <= room {
        return r;
    }
    r.on_hover_text(text).on_disabled_hover_text(text)
}
struct Row {
    entry: Entry,
    on: bool,
    language: String,
    name: String,
    default: bool,
}
impl Row {
    // Audios y subtítulos de un archivo.
    fn all(s: &Source, on: impl Fn(&Entry) -> bool, default: impl Fn(&Entry) -> bool) -> Vec<Row> {
        s.tracks
            .iter()
            .filter(|t| matches!(t.kind, Kind::Audio | Kind::Subtitle))
            .map(|t| Row {
                entry: t.clone(),
                on: on(t),
                language: t.language.clone(),
                name: t.name.clone(),
                default: default(t),
            })
            .collect()
    }
    fn check(&mut self, ui: &mut Ui) {
        let text = self.title();
        let room = ui.available_width() - ui.spacing().icon_width - ui.spacing().icon_spacing;
        ui.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
        let r = ui.checkbox(&mut self.on, &text);
        whole(ui, r, &text, room);
    }
    fn title(&self) -> String {
        let e = &self.entry;
        let kind = if e.kind == Kind::Audio {
            "Audio"
        } else {
            t!("Subtítulo", "Subtitle")
        };
        let mut text = format!("{kind} {} · {}", e.ordinal + 1, e.codec);
        match e.channels {
            Some(1) => text.push_str(" · mono"),
            Some(2) => text.push_str(t!(" · estéreo", " · stereo")),
            Some(n) => text.push_str(&tf!(" · {n} canales", " · {n} channels")),
            None => {}
        }
        if e.forced {
            text.push_str(t!(" · forzado", " · forced"));
        }
        text
    }
}
type Files = [PathBuf; 2];
// Última medición con confianza en pantalla.
struct Heard {
    files: Files,
    offset: f64,
    confidence: f64,
    weak: bool,
    // Subtítulo contra subtítulo: usó la película entera.
    whole: bool,
}
#[derive(Default)]
pub(super) struct Creator {
    open: bool,
    // None: aún no se busca. Some(None): no está.
    tool: Option<Option<PathBuf>>,
    files: Files,
    load: Option<Receiver<Result<[Source; 2]>>>,
    sources: Option<[Source; 2]>,
    // Pistas de A: marcadas, las que se copian.
    kept: Vec<Row>,
    // Pistas de B: marcadas, las que se agregan.
    rows: Vec<Row>,
    // La pista que se mide no se pudo reconocer en mkvmerge.
    lost: bool,
    // Pistas de A que mkvmerge no sabe copiar.
    missing: usize,
    output: PathBuf,
    // Avisos ya aceptados: si cambian, hay que volver a confirmarlos.
    agreed: Vec<Say>,
    error: Say,
    job: Option<Job>,
    // Mover la vista borra la confianza en pantalla; aquí se conserva la del offset actual.
    heard: Option<Heard>,
    // Pista de B que se medía al marcar las casillas.
    measured: (Option<usize>, usize),
}
impl Creator {
    /// Detiene mkvmerge y espera a que se borre el temporal.
    pub fn stop(&mut self) {
        self.job = None;
    }
    fn select(&mut self, slots: &[Slot; 2]) {
        self.measured = (slots[1].sub, slots[1].index);
        let [a, b] = self.sources.as_ref().unwrap();
        let count = |s: &Source, k| s.tracks.iter().filter(|t| t.kind == k).count();
        self.missing = slots[0]
            .info
            .tracks
            .len()
            .saturating_sub(count(a, Kind::Audio))
            + slots[0]
                .info
                .subs
                .len()
                .saturating_sub(count(a, Kind::Subtitle));
        let info = &slots[1].info;
        let measured = match slots[1].sub {
            Some(i) => info
                .subs
                .get(i)
                .and_then(|s| b.locate(Kind::Subtitle, i, &s.language, info.subs.len())),
            None => info
                .tracks
                .get(slots[1].index)
                .and_then(|t| b.locate(Kind::Audio, t.index, &t.language, info.tracks.len())),
        }
        .map(|t| t.id);
        self.lost = measured.is_none();
        self.rows = Row::all(b, |t| Some(t.id) == measured, |_| false);
        // Medir otra pista de B no cambia lo elegido en A.
        if self.kept.is_empty() {
            self.kept = Row::all(a, |_| true, |t| t.default);
        }
    }
}
fn plural(n: usize, one: &str, many: &str) -> Option<String> {
    match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {many}")),
    }
}
// Lo que se copia de A sin preguntar.
fn contents(s: &Source) -> String {
    let videos = s.tracks.iter().filter(|t| t.kind == Kind::Video).count();
    let parts: Vec<_> = [
        plural(videos, "video", "videos"),
        plural(
            s.chapters,
            t!("capítulo", "chapter"),
            t!("capítulos", "chapters"),
        ),
        plural(
            s.attachments,
            t!("adjunto", "attachment"),
            t!("adjuntos", "attachments"),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    parts.join(", ")
}
fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into()
}
/// Contenido con desplazamiento: deja abajo el sitio del pie, siempre a la misma altura.
fn page<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let height = ui.available_height() - ROW - LINE - 2. * GAP;
    let size = vec2(ui.available_width(), height);
    let scroll = ScrollArea::vertical().auto_shrink(false);
    let r = column(ui, size, |ui| scroll.show(ui, add).inner);
    rule(ui);
    r
}
fn main_button(ui: &Ui, text: Say) -> Button<'static> {
    let c = palette(ui);
    Button::new(RichText::new(&*text).color(c.on_main))
        .min_size(room(ui, &text))
        .fill(c.a)
}
fn created(ui: &mut Ui, warnings: &[Say]) {
    let text = if warnings.is_empty() {
        t!("MKV creado", "MKV created")
    } else {
        t!("MKV creado, con advertencias", "MKV created, with warnings")
    };
    ui.colored_label(palette(ui).a, text);
}
fn cancelled() -> &'static str {
    t!(
        "Cancelado. A y B siguen igual.",
        "Cancelled. A and B are unchanged."
    )
}
fn folder(ui: &mut Ui, path: &Path) {
    if ui.button(t!("Abrir carpeta", "Open folder")).clicked() {
        reveal(path);
    }
}
impl App {
    pub(super) fn verdict(&self) -> Verdict {
        let subs = self.sub_mode();
        // Los mismos puntos y el mismo ajuste que muestra el panel de resultados.
        let fitted: Vec<_> = if subs {
            self.points.iter().map(|p| (p.0, p.1)).collect()
        } else {
            crate::cuts::fitted(&self.points)
        };
        let film = self.sweep_verdict();
        // Con offset fijo en toda la película, este ajuste podría contradecirlo. Si después se
        // movió B, el veredicto ya no respalda el offset actual.
        let fixed = film
            .and_then(|f| f.offset)
            .is_some_and(|d| (d - self.offset).abs() < 20.);
        let fit = drift_fit(&fitted).filter(|_| !fixed);
        let heard = self.creator.heard.as_ref().filter(|h| {
            h.offset == self.offset
                && (self.slots.iter().zip(&h.files)).all(|(s, path)| &s.path == path)
        });
        judge(&Measured {
            offset: self.offset,
            confidence: heard.map(|h| h.confidence),
            weak: heard.is_some_and(|h| h.weak),
            points: &self.points,
            fitted: &fitted,
            steady: subs && fit.is_some_and(|f| captions::steady(&f, &self.points)),
            fit,
            subs,
            whole: fixed || subs && heard.is_some_and(|h| h.whole),
            unsure: film.is_some_and(|f| !f.sure),
            measuring: self.sweep.busy(),
            cuts: self.comparison.cuts.is_some() || self.cuts.text().is_some(),
            searching: self.cuts.busy(),
            drift: self.cuts.drift(&self.points),
            duration: self.slots[0].duration(),
            fps: self
                .slots
                .each_ref()
                .map(|s| s.info.video.as_ref().map(|v| v.fps())),
        })
    }
    /// Fila bajo los resultados y, si está abierta, la ventana.
    pub(super) fn create_mkv(&mut self, ui: &mut Ui) {
        if let Some(c) = self.confidence {
            let subs = self.sub_mode();
            self.creator.heard = Some(Heard {
                files: self.slots.each_ref().map(|s| s.path.clone()),
                offset: self.offset,
                confidence: c,
                weak: c < low(subs),
                // Con puntos, la confianza puede venir de «Ir a» un punto medido con audio.
                whole: subs && self.slots[0].sub.is_some() && self.points.is_empty(),
            });
        }
        let loaded = self.slots.iter().all(|s| {
            s.info.video.is_some() || !s.info.tracks.is_empty() || !s.info.subs.is_empty()
        });
        let state = self.creator.job.as_ref().map(Job::state);
        rule(ui);
        if !loaded && state.is_none() {
            self.creator.open = false;
        }
        let verdict = self.verdict();
        line(ui, |ui| {
            // «Nuevo» y «Ver» al final de la fila: el nombre del archivo no los mueve.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.new_button(ui);
                let more = match &state {
                    Some(State::Done { warnings, .. }) => !warnings.is_empty(),
                    Some(State::Cancelled) | None => false,
                    Some(_) => true,
                };
                if more && !self.creator.open && ui.button(t!("Ver", "Show")).clicked() {
                    self.creator.open = true;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| match &state {
                    Some(s @ (State::Working(_) | State::Checking)) => self.progress(ui, s, true),
                    _ => self.launcher(ui, state.as_ref(), &verdict, loaded),
                });
            });
        });
        // La barra pudo empezar otro recién: el trabajo de antes ya no existe.
        let state = state.filter(|_| self.creator.job.is_some());
        if self.creator.open {
            let mut open = true;
            // Anclada al centro, saltaría si cambiara de alto: mide siempre lo mismo.
            let screen = ui.ctx().content_rect();
            let size = vec2(694., 540.).min(screen.size() - vec2(40., 80.));
            Window::new(t!("Crear MKV", "Create MKV"))
                .id(Id::unique("ventana crear mkv"))
                .open(&mut open)
                .collapsible(false)
                .fixed_size(size)
                .pivot(Align2::CENTER_CENTER)
                .default_pos(screen.center())
                .show(ui.ctx(), |ui| {
                    // El ancho que da la ventana, o la barra del título queda más corta.
                    let inside = vec2(ui.available_width(), size.y);
                    column(ui, inside, |ui| match &state {
                        Some(state) => self.outcome(ui, state),
                        None => self.form(ui, &verdict),
                    })
                });
            self.creator.open &= open;
        }
        if self.creator.job.as_ref().is_some_and(Job::busy) || self.creator.load.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }
    /// «Crear MKV…» y, al lado, cómo terminó el anterior o por qué aún no se puede.
    fn launcher(&mut self, ui: &mut Ui, last: Option<&State>, verdict: &Verdict, loaded: bool) {
        let tool = loaded && self.creator.tool.get_or_insert_with(remux::find).is_some();
        let why = if !loaded {
            Some(say!(
                "Abre A y B para crear un archivo nuevo.",
                "Open A and B to create a new file."
            ))
        } else if !tool {
            Some(say!(
                "Falta mkvmerge. Instala MKVToolNix o deja mkvmerge{EXE} junto a mkv-offset{EXE}.",
                "mkvmerge is missing. Install MKVToolNix or put mkvmerge{EXE} next to mkv-offset{EXE}."
            ))
        } else {
            verdict.block.clone()
        };
        let create = main_button(ui, say!("Crear MKV…", "Create MKV…"));
        let create = ui.add_enabled(why.is_none(), create);
        if create.clicked() {
            self.begin();
        }
        if let Some(why) = &why {
            create.on_disabled_hover_text(&**why);
        }
        if loaded && !tool && ui.button(t!("Buscar de nuevo", "Search again")).clicked() {
            self.creator.tool = None;
        }
        let look = palette(ui);
        match (last, why) {
            (Some(State::Done { path, warnings }), _) => {
                created(ui, warnings);
                folder(ui, path);
                brief(ui, name(path));
            }
            (Some(State::Failed(e)), _) => {
                let text = tf!("No se pudo crear: {e}", "Could not create: {e}");
                brief(ui, RichText::new(text).color(look.error));
            }
            (Some(_), _) => {
                brief(ui, cancelled());
            }
            (None, Some(why)) if loaded => {
                brief(ui, RichText::new(&*why).color(look.b));
            }
            (None, Some(why)) => {
                brief(ui, RichText::new(&*why).weak());
            }
            (None, None) => {
                brief(
                    ui,
                    t!(
                        "Un archivo nuevo con las pistas que elijas de A y de B.",
                        "A new file with the tracks you choose from A and B."
                    ),
                );
            }
        }
    }
    fn new_button(&mut self, ui: &mut Ui) {
        let used = self.slots.iter().any(|s| !s.path.as_os_str().is_empty());
        if ui
            .add_enabled(used, button(ui, say!("Nuevo", "New")))
            .on_hover_text(t!(
                "Cierra A y B para empezar con otros archivos. Lo medido se recupera al volver a abrirlos.",
                "Close A and B to start with other files. Measurements come back when you open them again."
            ))
            .clicked()
        {
            self.start_over();
            ui.ctx().request_repaint();
        }
    }
    /// Como recién abierto. Un MKV que se está creando sigue su curso.
    fn start_over(&mut self) {
        self.sync_memory(true);
        self.reset();
        self.slots = Default::default();
        let App { center, span, .. } = App::default();
        (self.center, self.span) = (center, span);
        self.creator = Creator {
            tool: self.creator.tool.take(),
            job: self.creator.job.take().filter(Job::busy),
            ..Default::default()
        };
    }
    /// Avance de lo que se está creando.
    fn progress(&mut self, ui: &mut Ui, state: &State, short: bool) {
        let job = self.creator.job.as_ref().unwrap();
        let (n, text) = match state {
            State::Working(n) => (*n, tf!("Creando {n} %", "Creating {n}%")),
            _ => (
                100,
                t!("Comprobando el archivo…", "Checking the file…").into(),
            ),
        };
        ui.add(
            ProgressBar::new(n as f32 / 100.)
                .desired_width(if short { 220. } else { 560. })
                .text(text),
        );
        if job.cancelling() {
            ui.label(t!("Cancelando…", "Cancelling…"));
        } else if ui.button(t!("Cancelar", "Cancel")).clicked() {
            job.cancel();
        }
        if short {
            ui.add(Label::new(name(job.output())).truncate());
        }
    }
    // Abre el formulario con el offset y las pistas de ahora.
    fn begin(&mut self) {
        // Tras un fallo se conserva lo ya elegido.
        let last = self.creator.job.take();
        if last.is_none_or(|job| matches!(job.state(), State::Done { .. })) {
            self.creator.files = Files::default();
        }
        self.creator.open = true;
    }
    fn outcome(&mut self, ui: &mut Ui, state: &State) {
        match state {
            State::Working(_) | State::Checking => {
                page(ui, |ui| {
                    ui.label(tf!(
                        "Guardando {}",
                        "Saving {}",
                        self.creator.job.as_ref().unwrap().output().display()
                    ));
                    ui.small(t!(
                        "Puedes cerrar esta ventana y seguir usando el programa.",
                        "You can close this window and keep using the program."
                    ));
                });
                line(ui, |ui| self.progress(ui, state, false));
            }
            State::Done { path, warnings } => {
                page(ui, |ui| {
                    created(ui, warnings);
                    ui.label(path.display().to_string());
                    for w in warnings {
                        ui.colored_label(palette(ui).b, &**w);
                    }
                });
                line(ui, |ui| {
                    if ui.add(main_button(ui, say!("Aceptar", "OK"))).clicked() {
                        self.creator.open = false;
                    }
                    folder(ui, path);
                });
            }
            State::Cancelled | State::Failed(_) => {
                page(ui, |ui| match state {
                    State::Failed(e) => {
                        let text = tf!("No se pudo crear: {e}", "Could not create: {e}");
                        ui.colored_label(palette(ui).error, text)
                    }
                    _ => ui.label(cancelled()),
                });
                line(ui, |ui| {
                    if ui.button(t!("Volver", "Back")).clicked() {
                        self.begin();
                    }
                });
            }
        }
    }
    fn prepare(&mut self) {
        let files = self.slots.each_ref().map(|s| s.path.clone());
        let c = &mut self.creator;
        if c.files != files {
            c.files = files.clone();
            c.sources = None;
            c.kept.clear();
            c.rows.clear();
            c.error.clear();
            c.agreed.clear();
            // Completa: abierto desde una terminal, puede venir sin carpeta.
            let a = std::path::absolute(&files[0]);
            c.output = remux::suggest(a.as_deref().unwrap_or(&files[0]));
            let tool = c.tool.clone().flatten().unwrap_or_default();
            let (tx, rx) = mpsc::channel();
            c.load = Some(rx);
            thread::spawn(move || {
                let read = || -> Result<_> {
                    Ok([
                        remux::identify(&tool, &files[0])?,
                        remux::identify(&tool, &files[1])?,
                    ])
                };
                let _ = tx.send(read());
            });
        }
        if let Some(rx) = &c.load {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(Ok(s)) => {
                    c.sources = Some(s);
                    c.select(&self.slots);
                }
                Ok(Err(e)) => c.error = Say::of(|| format!("{e:#}")),
                Err(_) => c.error = say!("Lectura interrumpida", "Reading interrupted"),
            }
            self.creator.load = None;
        } else if c.sources.is_some() && c.measured != (self.slots[1].sub, self.slots[1].index) {
            c.select(&self.slots);
        }
    }
    fn form(&mut self, ui: &mut Ui, verdict: &Verdict) {
        self.prepare();
        let sure = page(ui, |ui| self.choices(ui, verdict));
        line(ui, |ui| self.launch(ui, verdict.sync, sure));
    }
    /// Devuelve si ya se aceptaron los avisos, o nada si aún no hay qué crear.
    fn choices(&mut self, ui: &mut Ui, verdict: &Verdict) -> Option<bool> {
        let c = &mut self.creator;
        if let Some(why) = &verdict.block {
            ui.colored_label(palette(ui).b, &**why);
            return None;
        }
        let Some([a, b]) = &c.sources else {
            if c.error.is_empty() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(t!("Leyendo las pistas…", "Reading tracks…"));
                });
            } else {
                ui.colored_label(palette(ui).error, &*c.error);
            }
            return None;
        };
        ui.label(t!(
            "Se guarda un archivo nuevo. A y B no se modifican.",
            "A new file is saved. A and B are not modified."
        ));
        ui.add_space(6.);
        let sync = verdict.sync;
        ui.colored_label(
            palette(ui).a,
            t!(
                "De A se copia lo marcado",
                "Checked tracks are copied from A"
            ),
        );
        let always = contents(a);
        if !always.is_empty() {
            ui.label(tf!("Siempre se copia: {always}", "Always copied: {always}"));
        }
        if !c.kept.is_empty() {
            header(ui);
        }
        for (i, r) in c.kept.iter_mut().enumerate() {
            let replaced =
                (c.rows.iter()).any(|b| b.on && b.default && b.entry.kind == r.entry.kind);
            cells(ui, i % 2 == 0, |ui, column| {
                if column == 0 {
                    return r.check(ui);
                }
                ui.add_enabled_ui(r.on, |ui| match column {
                    1 => {
                        brief(ui, language(&r.language));
                    }
                    2 if r.name.is_empty() => {
                        brief(ui, RichText::new(t!("Sin nombre", "No name")).weak());
                    }
                    2 => {
                        brief(ui, &r.name);
                    }
                    _ if r.default && replaced => {
                        ui.label(t!("No", "No")).on_hover_text(t!(
                            "La marca pasa a la pista elegida de B.",
                            "The flag moves to the track chosen from B."
                        ));
                    }
                    _ => {
                        ui.label(if r.default {
                            t!("Sí", "Yes")
                        } else {
                            t!("No", "No")
                        });
                    }
                });
            });
        }
        ui.add_space(6.);
        ui.colored_label(
            palette(ui).b,
            tf!(
                "De B se agrega, {}{}",
                "Added from B, {}{}",
                if sync.ms == 0 && sync.ratio.is_none() {
                    t!("sin moverla", "without moving it").into()
                } else {
                    tf!("con {:+} ms", "with {:+} ms", sync.ms)
                },
                if sync.ratio.is_some() {
                    t!(" y la velocidad corregida", " and corrected speed")
                } else {
                    ""
                }
            ),
        );
        if c.lost {
            ui.label(t!(
                "Elige las pistas: no se pudo reconocer la que estás midiendo.",
                "Choose the tracks: the one you are measuring could not be identified."
            ));
        }
        let mut chosen = None;
        header(ui);
        for (i, r) in c.rows.iter_mut().enumerate() {
            let fits = sync.ratio.is_none() || r.entry.kind == Kind::Subtitle;
            r.on &= fits;
            cells(ui, i % 2 == 0, |ui, column| {
                match column {
                    0 => {
                        ui.add_enabled_ui(fits, |ui| r.check(ui));
                    }
                    1 => {
                        let text = language(&r.language);
                        let shown = ui.add_enabled_ui(r.on, |ui| {
                            ComboBox::from_id_salt(("idioma", i))
                                .width(COLUMNS[0])
                                .truncate()
                                .selected_text(&text)
                                .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                                .show_ui(ui, |ui| {
                                    for (code, _, names) in LANGUAGES {
                                        let text = names[lang::current() as usize];
                                        if ui.selectable_label(r.language == code, text).clicked() {
                                            r.language = code.into();
                                            ui.close();
                                        }
                                    }
                                    ui.horizontal(|ui| {
                                        ui.label(t!("Otro código", "Other code"));
                                        let edit = TextEdit::singleline(&mut r.language);
                                        ui.add(edit.desired_width(60.));
                                    });
                                })
                                .response
                        });
                        // Sin los márgenes ni la flecha.
                        whole(ui, shown.inner, &text, COLUMNS[0] - 30.);
                    }
                    2 => {
                        let edit = TextEdit::singleline(&mut r.name)
                            .min_size(vec2(COLUMNS[1], 0.))
                            .desired_width(COLUMNS[1])
                            .hint_text(t!("Sin nombre", "No name"));
                        let shown = ui.add_enabled(r.on, edit);
                        whole(ui, shown, &r.name, COLUMNS[1] - 8.);
                    }
                    _ => {
                        if ui
                            .add_enabled(r.on, Checkbox::without_text(&mut r.default))
                            .on_hover_text(t!(
                                "El reproductor la elige sola. Se quita esa marca a la pista de A del mismo tipo.",
                                "The player picks it automatically. The A track of the same type loses this flag."
                            ))
                            .changed()
                            && r.default
                        {
                            chosen = Some((i, r.entry.kind));
                        }
                    }
                }
            });
        }
        if let Some((i, kind)) = chosen {
            for (j, r) in c.rows.iter_mut().enumerate() {
                r.default &= j == i || r.entry.kind != kind;
            }
        }
        if sync.ratio.is_some() && c.rows.iter().any(|r| r.entry.kind == Kind::Audio) {
            ui.colored_label(palette(ui).b, t!(
                    "B va a otra velocidad. Los subtítulos se corrigen al crear el archivo. El audio no: conviértelo antes con el comando de FFmpeg del panel de resultados y abre como B el archivo que resulte.",
                    "B runs at a different speed. Subtitles are corrected when the file is created. Audio is not: convert it first with the FFmpeg command in the results panel and open the resulting file as B."
                ));
        }
        let fonts = b.fonts.len();
        if fonts > 0
            && c.rows
                .iter()
                .any(|r| r.on && remux::styled(&r.entry.codec_id))
        {
            ui.label(if fonts == 1 {
                t!(
                    "También se copia 1 fuente de B para ver bien el subtítulo.",
                    "1 font from B is also copied so the subtitle displays correctly."
                )
                .into()
            } else {
                tf!(
                    "También se copian {fonts} fuentes de B para ver bien el subtítulo.",
                    "{fonts} fonts from B are also copied so the subtitle displays correctly."
                )
            });
        }
        ui.add_space(6.);
        ui.horizontal(|ui| {
            tag(ui, say!("Guardar como", "Save as"));
            if ui.add(button(ui, say!("Cambiar…", "Change…"))).clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Matroska", &extensions(&["mkv"]))
                    .set_directory(c.output.parent().unwrap_or(Path::new("")))
                    .set_file_name(name(&c.output))
                    .save_file()
            {
                c.error = remux::check_output(&path, &a.path, &b.path)
                    .err()
                    .map_or_else(Say::default, |e| Say::of(|| format!("{e}")));
                c.output = path;
            }
            // Después del botón: un nombre largo no lo saca de la ventana.
            brief(ui, RichText::new(name(&c.output)).strong());
        });
        if let Some(folder) = c.output.parent() {
            ui.add(Label::new(tf!("En {}", "In {}", folder.display())).truncate());
        }
        let mut doubts = verdict.doubts.clone();
        if c.missing > 0 {
            doubts.push(if c.missing == 1 {
                say!(
                    "mkvmerge no reconoce 1 pista de A: no estará en el archivo nuevo.",
                    "mkvmerge doesn't recognize 1 track from A: it won't be in the new file."
                )
            } else {
                say!(
                    "mkvmerge no reconoce {} pistas de A: no estarán en el archivo nuevo.",
                    "mkvmerge doesn't recognize {} tracks from A: they won't be in the new file.",
                    c.missing
                )
            });
        }
        let mut audios = (c.kept.iter().chain(&c.rows))
            .filter(|r| r.entry.kind == Kind::Audio)
            .peekable();
        if audios.peek().is_some() && !audios.any(|r| r.on) {
            doubts.push(say!(
                "El archivo nuevo quedará sin audio.",
                "The new file will have no audio."
            ));
        }
        if let Some(note) = &verdict.note {
            ui.add_space(6.);
            ui.label(&**note);
        }
        if !doubts.is_empty() {
            ui.add_space(6.);
            for d in &doubts {
                ui.colored_label(palette(ui).b, &**d);
            }
            let mut sure = c.agreed == doubts;
            if ui
                .checkbox(
                    &mut sure,
                    t!("Lo sé, crear de todos modos", "I understand, create anyway"),
                )
                .changed()
            {
                c.agreed = if sure { doubts.clone() } else { vec![] };
            }
        }
        Some(doubts.is_empty() || c.agreed == doubts)
    }
    /// Pie de la ventana: Crear y por qué no se puede todavía.
    fn launch(&mut self, ui: &mut Ui, sync: remux::Sync, sure: Option<bool>) {
        let c = &mut self.creator;
        let (Some([a, b]), Some(sure)) = (&c.sources, sure) else {
            ui.add_enabled(false, main_button(ui, say!("Crear", "Create")));
            return;
        };
        let tracks: Vec<_> = c
            .rows
            .iter()
            .filter(|r| r.on)
            .map(|r| Added {
                id: r.entry.id,
                language: r.language.clone(),
                name: r.name.trim().into(),
                default: r.default,
            })
            .collect();
        let ready = !tracks.is_empty() && tracks.iter().all(|t| valid(&t.language)) && sure;
        if ui
            .add_enabled(ready, main_button(ui, say!("Crear", "Create")))
            .clicked()
        {
            let plan = Plan {
                a: a.clone(),
                b: b.clone(),
                sync,
                tracks: tracks.clone(),
                without: (c.kept.iter().filter(|r| !r.on))
                    .map(|r| r.entry.id)
                    .collect(),
                output: c.output.clone(),
            };
            let tool = c.tool.clone().flatten().unwrap_or_default();
            match remux::start(&tool, plan) {
                Ok(job) => c.job = Some(job),
                Err(e) => c.error = Say::of(|| format!("{e:#}")),
            }
        }
        if !c.error.is_empty() {
            let color = palette(ui).error;
            brief(ui, RichText::new(&*c.error).color(color));
        } else if tracks.is_empty() {
            brief(
                ui,
                t!(
                    "Elige al menos una pista de B.",
                    "Choose at least one track from B."
                ),
            );
        } else if !sure {
            brief(
                ui,
                t!(
                    "Para crear, marca «Lo sé» bajo los avisos.",
                    "To create, check \"I understand\" below the warnings."
                ),
            );
        } else if !ready {
            brief(
                ui,
                t!("Revisa el código de idioma.", "Check the language code."),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lang::Lang, ui::tests::translated};
    fn entry(id: u64, kind: Kind, ordinal: usize, codec_id: &str) -> Entry {
        Entry {
            id,
            kind,
            ordinal,
            codec: codec_id.into(),
            codec_id: codec_id.into(),
            language: "spa".into(),
            name: String::new(),
            default: true,
            forced: false,
            channels: None,
            bytes: None,
        }
    }
    // Par con las pistas ya leídas: B trae el audio con un TID que no es el de ffprobe.
    fn app() -> App {
        let mut app = App::default();
        app.creator.tool = Some(Some("mkvmerge.exe".into()));
        for (slot, name) in app.slots.iter_mut().zip(["A.mkv", "B.mkv"]) {
            slot.path = name.into();
            slot.info.duration = 7200.;
            slot.info.tracks.push(Track {
                language: "spa".into(),
                ..Default::default()
            });
            slot.info.subs.push(crate::probe::Sub {
                language: "spa".into(),
                ..Default::default()
            });
        }
        app
    }
    fn load(app: &mut App) {
        let source = |name: &str| Source {
            path: name.into(),
            size: 1,
            duration: None,
            tracks: vec![
                entry(4, Kind::Audio, 0, "A_AC3"),
                entry(7, Kind::Subtitle, 0, "S_TEXT/ASS"),
            ],
            fonts: vec![1, 2],
            attachments: 2,
            chapters: 12,
            titled: false,
            charset: None,
        };
        let c = &mut app.creator;
        c.open = true;
        c.files = ["A.mkv".into(), "B.mkv".into()];
        c.output = "salida.mkv".into();
        c.sources = Some([source("A.mkv"), source("B.mkv")]);
        c.select(&app.slots);
    }
    fn text(app: &mut App) -> String {
        let ctx = Context::default();
        let mut all = String::new();
        // Una ventana nueva se mide en el primer cuadro y se pinta en el segundo.
        for _ in 0..3 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1500., 800.))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.create_mkv(ui));
            out.textures_delta.clear();
            all = format!("{:?}", out.shapes);
        }
        all
    }
    #[test]
    fn bloquea_y_avisa() {
        let mut app = app();
        app.offset = 2000.;
        assert!(text(&mut app).contains("las pistas que elijas de A y de B"));
        app.points = vec![(20., 2000., Some(0.9)), (280., 5000., Some(0.9))];
        assert!(text(&mut app).contains("puede haber un corte"));
        app.points.clear();
        app.comparison.cuts = Some(say!("El offset cambia", "The offset changes"));
        load(&mut app);
        let shown = text(&mut app);
        assert!(shown.contains("Con cortes no se puede") && !shown.contains("Guardar como"));
        app.comparison.cuts = None;
        app.creator.tool = Some(None);
        app.creator.open = false;
        assert!(text(&mut app).contains("Falta mkvmerge"));
    }
    #[test]
    fn formulario() {
        let mut app = app();
        load(&mut app);
        let on = |app: &App| app.creator.rows.iter().map(|r| r.on).collect::<Vec<_>>();
        assert_eq!(on(&app), [true, false]);
        let shown = text(&mut app);
        assert!(shown.contains("Siempre se copia: 12 capítulos, 2 adjuntos"));
        assert!(shown.contains("De A se copia lo marcado"));
        assert!(app.creator.kept.iter().all(|r| r.on));
        assert!(!shown.contains("sin audio"));
        // Sin medir pide confirmarlo.
        assert!(shown.contains("ninguna medición") && shown.contains("Lo sé"));
        // La confianza sigue valiendo al mover la vista, no al mover B.
        app.offset = 2500.;
        app.confidence = Some(0.03);
        text(&mut app);
        app.confidence = None;
        assert!(text(&mut app).contains("poca confianza (3.0 %)"));
        app.offset = 2600.;
        let shown = text(&mut app);
        assert!(!shown.contains("poca confianza") && shown.contains("a mano"));
        // Con otra velocidad, el audio se desmarca y no se puede elegir.
        app.points = [(30., 928.8), (150., 5843.9), (270., 10758.9)]
            .map(|(t, d)| (t, d, Some(0.9)))
            .to_vec();
        let shown = text(&mut app);
        assert_eq!(on(&app), [false, false]);
        assert!(shown.contains("-313 ms y la velocidad corregida"));
        assert!(shown.contains("B va a otra velocidad"));
        app.creator.rows[1].on = true;
        assert!(text(&mut app).contains("copian 2 fuentes"));
        // Sin audio de B, quitar el de A deja el archivo sin ninguno y hay que aceptarlo.
        app.creator.kept[0].on = false;
        assert!(text(&mut app).contains("quedará sin audio."));
        app.creator.kept[0].on = true;
        assert!(!text(&mut app).contains("quedará sin audio."));
    }
    #[test]
    fn lo_elegido_en_a_se_conserva() {
        let mut app = app();
        load(&mut app);
        let ctx = Context::default();
        let titles = |app: &mut App| {
            let all = frame(app, &ctx, vec![]).into_iter();
            all.filter(|t| t.text.starts_with("Audio 1 "))
                .collect::<Vec<_>>()
        };
        for _ in 0..3 {
            titles(&mut app);
        }
        let found = titles(&mut app);
        assert_eq!(found.len(), 2);
        click(&mut app, &ctx, found[0].rect.center());
        let on = |app: &App| app.creator.kept.iter().map(|r| r.on).collect::<Vec<_>>();
        assert_eq!(on(&app), [false, true]);
        assert!(app.creator.rows[0].on);
        // Se mide otra pista de B: cambia lo marcado en B, no en A.
        app.slots[1].sub = Some(0);
        frame(&mut app, &ctx, vec![]);
        assert!(!app.creator.rows[0].on && app.creator.rows[1].on);
        assert_eq!(on(&app), [false, true]);
        // Tras un fallo se vuelve al formulario con lo mismo.
        let [a, b] = app.creator.sources.clone().unwrap();
        let plan = Plan {
            a,
            b,
            sync: remux::Sync { ms: 0, ratio: None },
            tracks: vec![Added {
                id: 7,
                language: "es".into(),
                name: String::new(),
                default: false,
            }],
            without: vec![4],
            output: std::env::temp_dir().join(format!("fallo-{}.mkv", std::process::id())),
        };
        let job = remux::start(Path::new("no-existe.exe"), plan).unwrap();
        while job.busy() {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(job.state(), State::Failed(_)));
        app.creator.job = Some(job);
        frame(&mut app, &ctx, vec![]);
        let all = frame(&mut app, &ctx, vec![]);
        let back = all.iter().find(|t| t.text == "Volver").unwrap();
        click(&mut app, &ctx, back.rect.center());
        assert!(app.creator.job.is_none());
        assert_eq!(on(&app), [false, true]);
        // Crear otro y abrir de nuevo empiezan de cero.
        app.creator.files = Files::default();
        app.prepare();
        assert!(app.creator.kept.is_empty() && app.creator.rows.is_empty());
        load(&mut app);
        assert_eq!(on(&app), [true, true]);
    }
    fn done(warnings: Vec<Say>) -> State {
        let path = "salida.mkv".into();
        State::Done { path, warnings }
    }
    fn ended(app: &mut App, state: State) {
        app.creator.job = Some(Job::ended(state, "salida.mkv".into()));
    }
    fn press(app: &mut App, ctx: &Context, button: &str) {
        for _ in 0..3 {
            frame(app, ctx, vec![]);
        }
        let all = frame(app, ctx, vec![]);
        let mut found = all.iter().filter(|t| t.text == button);
        let at = found.next().expect(button).rect.center();
        click(app, ctx, at);
    }
    // El botón de la barra borra el trabajo terminado con la ventana abierta o por abrir.
    #[test]
    fn empezar_otro_desde_la_barra() {
        let failed = State::Failed(say!("falla", "failure"));
        for state in [done(vec![]), State::Cancelled, failed] {
            for open in [false, true] {
                let mut app = app();
                load(&mut app);
                app.creator.open = open;
                app.creator.job = Some(Job::ended(state.clone(), "salida.mkv".into()));
                press(&mut app, &Context::default(), "Crear MKV…");
                assert!(app.creator.job.is_none() && app.creator.open);
            }
        }
    }
    #[test]
    fn aceptar_vuelve_y_nuevo_empieza_de_cero() {
        let mut app = app();
        load(&mut app);
        let ctx = Context::default();
        app.offset = 2500.;
        app.points = vec![(30., 2500., Some(0.9))];
        app.creator.job = Some(Job::ended(done(vec![]), "salida.mkv".into()));
        press(&mut app, &ctx, "Aceptar");
        // La barra sigue diciendo qué se creó.
        assert!(!app.creator.open && app.creator.job.is_some());
        assert!(text(&mut app).contains("MKV creado"));
        press(&mut app, &ctx, "Nuevo");
        assert!(app.creator.job.is_none() && !app.creator.open);
        assert!(app.slots.iter().all(|s| s.path.as_os_str().is_empty()));
        assert!(app.offset == 0. && app.points.is_empty() && app.creator.sources.is_none());
        assert!(text(&mut app).contains("Abre A y B para crear"));
        // Sin nada abierto no hay nada que cerrar.
        app.offset = 1.;
        press(&mut app, &ctx, "Nuevo");
        assert_eq!(app.offset, 1.);
    }
    #[test]
    fn nuevo_no_corta_lo_que_se_esta_creando() {
        let (stop, wait) = mpsc::channel::<()>();
        let worker = thread::spawn(move || _ = wait.recv());
        let mut app = app();
        load(&mut app);
        app.creator.open = false;
        app.creator.job = Some(Job::running(worker, "salida.mkv".into()));
        let ctx = Context::default();
        press(&mut app, &ctx, "Nuevo");
        assert!(
            app.creator
                .job
                .as_ref()
                .is_some_and(|j| j.busy() && !j.cancelling())
        );
        assert!(app.slots[0].path.as_os_str().is_empty());
        // Se puede volver a ver su avance, y la barra sigue ahí.
        press(&mut app, &ctx, "Ver");
        assert!(app.creator.open);
        drop(stop);
    }
    #[test]
    fn la_predeterminada_de_b_quita_la_de_a() {
        let mut app = app();
        load(&mut app);
        let ctx = Context::default();
        let marks = |app: &mut App| {
            for _ in 0..3 {
                frame(app, &ctx, vec![]);
            }
            let all = frame(app, &ctx, vec![]).into_iter().map(|t| t.text);
            all.filter(|t| t == "Sí" || t == "No").collect::<Vec<_>>()
        };
        assert_eq!(marks(&mut app), ["Sí", "Sí"]);
        app.creator.rows[0].default = true;
        assert_eq!(marks(&mut app), ["No", "Sí"]);
        // Una pista de B sin marcar no se agrega: no cuenta.
        app.creator.rows[0].on = false;
        assert_eq!(marks(&mut app), ["Sí", "Sí"]);
    }
    #[test]
    fn todo_traducido() {
        let speed = |app: &mut App| {
            app.points = [(30., 928.8), (150., 5843.9), (270., 10758.9)]
                .map(|(t, d)| (t, d, Some(0.9)))
                .to_vec()
        };
        type State = (&'static str, fn(&mut App));
        let changes: [State; 15] = [
            ("sin medir", |_| {}),
            ("a mano", |app| app.offset = 2500.),
            ("velocidad", speed),
            ("cortes", |app| {
                app.comparison.cuts = Some(say!("El offset cambia", "The offset changes"))
            }),
            ("sin pistas de B", |app| app.creator.rows[0].on = false),
            ("sin audio", |app| {
                app.creator.kept[0].on = false;
                app.creator.rows[0].on = false;
                app.creator.rows[1].on = true;
            }),
            ("falta una pista", |app| app.creator.missing = 1),
            ("faltan pistas", |app| {
                app.creator.missing = 2;
                app.creator.lost = true;
            }),
            ("código", |app| {
                app.creator.agreed = app.verdict().doubts;
                app.creator.rows[0].language = "?".into();
            }),
            ("leyendo", |app| app.creator.sources = None),
            ("creado", |app| ended(app, done(vec![]))),
            ("creado con avisos", |app| {
                ended(app, done(vec![say!("Un aviso", "A warning")]));
                app.creator.open = false;
            }),
            ("cancelado", |app| ended(app, remux::State::Cancelled)),
            ("falló", |app| {
                ended(
                    app,
                    remux::State::Failed(say!("No hay espacio", "Not enough space")),
                )
            }),
            ("sin mkvmerge", |app| {
                app.creator.tool = Some(None);
                app.creator.open = false;
            }),
        ];
        for (state, change) in changes {
            translated(state, || {
                let mut app = app();
                load(&mut app);
                change(&mut app);
                let ctx = Context::default();
                for _ in 0..3 {
                    frame(&mut app, &ctx, vec![]);
                }
                frame(&mut app, &ctx, vec![])
            });
        }
    }
    #[test]
    fn lo_aceptado_vale_en_ambos_idiomas() {
        let mut app = app();
        load(&mut app);
        app.offset = 2500.;
        text(&mut app);
        app.creator.agreed = app.verdict().doubts;
        assert!(!text(&mut app).contains("Para crear, marca"));
        lang::with(Lang::En, || {
            let shown = text(&mut app);
            assert!(shown.contains("I understand, create anyway"));
            assert!(!shown.contains("To create, check"));
            app.creator.agreed.clear();
            assert!(text(&mut app).contains("To create, check"));
        });
    }
    #[test]
    fn columnas_alineadas() {
        for lang in Lang::ALL {
            lang::with(lang, columnas_alineadas_en);
        }
    }
    fn columnas_alineadas_en() {
        let mut app = app();
        load(&mut app);
        let ctx = Context::default();
        let columns = |app: &mut App| {
            for _ in 0..3 {
                frame(app, &ctx, vec![]);
            }
            let all = frame(app, &ctx, vec![]);
            [
                t!("Pista", "Track"),
                t!("Idioma", "Language"),
                t!("Nombre", "Name"),
                t!("Predeterminada", "Default"),
                "Audio 1 ",
            ]
            .map(|name| {
                let found = all.iter().filter(|t| t.text.starts_with(name));
                let found: Vec<_> = found.map(|t| (t.rect.min.x, t.cut)).collect();
                assert_eq!(found.len(), 2, "{name}");
                assert_eq!(found[0].0, found[1].0, "{name}");
                (found[0].0, found.iter().any(|t| t.1))
            })
        };
        let first = columns(&mut app);
        assert!(first.iter().all(|c| !c.1), "{first:?}");
        // Textos que no caben: se recortan y nada se corre.
        let c = &mut app.creator;
        for r in c.kept.iter_mut().chain(&mut c.rows) {
            r.entry.codec = "Códec larguísimo ".repeat(9);
            r.language = "x".repeat(90);
            r.name = "Nombre larguísimo ".repeat(9);
        }
        // El nombre largo también empieza por «Nombre»: fuera, para contar solo encabezados.
        c.kept.iter_mut().for_each(|r| r.name.insert(0, '·'));
        c.rows.iter_mut().for_each(|r| r.name.insert(0, '·'));
        let long = columns(&mut app);
        assert!(long[4].1, "no se recortó");
        assert_eq!(first.map(|c| c.0), long.map(|c| c.0));
    }
    // Un cuadro de la ventana, con lo que haga el puntero.
    fn frame(
        app: &mut App,
        ctx: &Context,
        events: Vec<eframe::egui::Event>,
    ) -> Vec<crate::ui::tests::Text> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1500., 800.))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.create_mkv(ui));
        out.textures_delta.clear();
        crate::ui::tests::texts(&out)
    }
    fn click(app: &mut App, ctx: &Context, pos: Pos2) {
        use eframe::egui::Event as Input;
        for pressed in [None, Some(true), Some(false), None] {
            let mut events = vec![Input::PointerMoved(pos)];
            events.extend(pressed.map(|pressed| Input::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }));
            frame(app, ctx, events);
        }
    }
    #[test]
    fn el_boton_abre() {
        let mut app = app();
        // Sin mkvmerge de verdad: solo importa que se abra y pida las pistas.
        click(&mut app, &Context::default(), pos2(40., 22.));
        assert!(app.creator.open && app.creator.files[1] == Path::new("B.mkv"));
    }
    // Tamaño de la ventana y lugar del botón Crear, ya estable.
    fn window(app: &mut App, ctx: &Context, screen: Vec2) -> (Rect, Rect) {
        let mut button = Rect::NOTHING;
        for _ in 0..4 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.create_mkv(ui));
            out.textures_delta.clear();
            let found = crate::ui::tests::texts(&out);
            let found = found.iter().find(|t| t.text == t!("Crear", "Create"));
            button = found.map_or(Rect::NOTHING, |t| t.rect);
        }
        let area = ctx.memory(|m| m.area_rect(Id::unique("ventana crear mkv")));
        (area.expect("sin ventana"), button)
    }
    #[test]
    fn la_ventana_no_cambia_de_tamano() {
        for lang in Lang::ALL {
            lang::with(lang, la_ventana_no_cambia_de_tamano_en);
        }
    }
    fn la_ventana_no_cambia_de_tamano_en() {
        for screen in [vec2(1540., 820.), vec2(1100., 680.), vec2(1100., 400.)] {
            let mut app = app();
            load(&mut app);
            let ctx = Context::default();
            let first = window(&mut app, &ctx, screen);
            let all = Rect::from_min_size(Pos2::ZERO, screen);
            assert!(all.contains_rect(first.0), "{first:?}");
            assert!(first.0.contains_rect(first.1), "{first:?}");
            assert!(first.0.width() >= 680. && first.0.width() < 720.);
            let changes: [fn(&mut App); 9] = [
                |app| app.creator.rows[1].on = true,
                |app| {
                    for i in 0..25 {
                        app.creator.kept.push(Row {
                            entry: entry(20 + i, Kind::Subtitle, i as usize + 1, "S_TEXT/UTF8"),
                            on: true,
                            language: "spa".into(),
                            name: "Nombre ".repeat(i as usize),
                            default: false,
                        });
                    }
                },
                |app| app.creator.kept.iter_mut().for_each(|r| r.on = false),
                |app| {
                    app.creator.error =
                        Say::of(|| t!("No hay espacio ", "Not enough space ").repeat(30))
                },
                |app| app.creator.rows.iter_mut().for_each(|r| r.on = false),
                |app| {
                    let c = &mut app.creator;
                    for i in 0..20 {
                        c.rows.push(Row {
                            entry: entry(20 + i, Kind::Subtitle, i as usize, "S_TEXT/UTF8"),
                            on: true,
                            language: "spa".into(),
                            name: String::new(),
                            default: false,
                        });
                    }
                },
                |app| {
                    app.points = [(30., 928.8), (150., 5843.9), (270., 10758.9)]
                        .map(|(t, d)| (t, d, Some(0.9)))
                        .to_vec()
                },
                |app| app.comparison.cuts = Some(say!("El offset cambia", "The offset changes")),
                // Leyendo las pistas.
                |app| {
                    app.comparison.cuts = None;
                    app.creator.sources = None;
                    app.creator.error.clear();
                },
            ];
            for (k, change) in changes.into_iter().enumerate() {
                change(&mut app);
                assert_eq!(window(&mut app, &ctx, screen), first, "{screen:?} {k}");
            }
        }
    }
    #[test]
    fn idiomas() {
        assert_eq!(language("spa"), "Español (spa)");
        assert_eq!(language("es-419"), "Español latino (es-419)");
        assert_eq!(language("eu"), "eu");
        lang::with(Lang::En, || {
            assert_eq!(language("spa"), "Spanish (spa)");
            assert_eq!(language("pt-BR"), "Portuguese (Brazil) (pt-BR)");
        });
        assert!(valid("pt-BR") && !valid("") && !valid("es:x"));
    }
}
