// Medir toda la película: hilo de medición, avance, resultado y deshacer.
use super::*;
use crate::{
    cuts::Outcome,
    lang::{Say, say, t, tf},
    memory::{Film, Point},
    survey::{self, Control, Report, Verdict},
};
use std::{
    path::Path,
    sync::{Mutex, atomic::Ordering::Relaxed},
    time::Instant,
};

/// Lo que dura la marca de prioridad: una ventana minimizada no se redibuja y no la renueva.
const FRESH: Duration = Duration::from_millis(300);
// Ruta, pista de audio y subtítulo de cada ranura.
type Source = [(PathBuf, usize, Option<usize>); 2];
enum Found {
    Block(usize, usize, Arc<Block>, Box<Analysis>),
    Done(Report),
}
/// Por lado, la última vez que a la vista le faltaba algo de ese archivo.
#[derive(Default)]
struct Wanted([Mutex<Option<Instant>>; 2]);
impl Wanted {
    fn set(&self, side: usize, on: bool) {
        *self.0[side].lock().unwrap() = on.then(Instant::now);
    }
    fn active(&self, side: usize) -> bool {
        self.0[side]
            .lock()
            .unwrap()
            .is_some_and(|t| t.elapsed() < FRESH)
    }
    /// Un solo ffmpeg de análisis por archivo, y la vista va primero.
    fn turn(&self, control: &Control, side: usize, path: &Path) -> Result<Reservation> {
        loop {
            control.check()?;
            if !self.active(side)
                && let Some(r) = Reservation::take(path)
            {
                return Ok(r);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}
struct Job {
    control: Arc<Control>,
    wanted: Arc<Wanted>,
    source: Source,
    // Había una búsqueda de cortes en curso: si esto no la reemplaza, sigue.
    resume: bool,
    rx: Receiver<Result<Found>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.control.stop();
    }
}
pub(super) use crate::memory::Kind;
struct Note {
    // Puntos a los que corresponde. Si cambian, deja de mostrarse.
    points: Vec<Point>,
    film: Film,
}
/// Lo que una medición cambia además del offset.
#[derive(Default)]
struct State {
    points: Vec<Point>,
    cuts: breaks::Cuts,
    subs: Option<Say>,
    note: Option<Note>,
}
/// Paso del historial que aplicó una medición. Guarda el otro lado: lo de antes si está
/// hecho, lo medido si está deshecho.
struct Mark {
    depth: usize,
    undone: bool,
    state: State,
}
#[derive(Default)]
pub(super) struct Sweep {
    job: Option<Job>,
    note: Option<Note>,
    marks: Vec<Mark>,
}
impl Sweep {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
}
impl App {
    fn source(&self) -> Source {
        self.slots
            .each_ref()
            .map(|s| (s.path.clone(), s.index, s.sub))
    }
    pub(super) fn sweep_controls(&mut self, ui: &mut Ui) {
        if let Some(job) = &self.sweep.job {
            let c = &job.control;
            let text: String = if c.searching.load(Relaxed) {
                t!(
                    "Buscando dónde cambia el offset",
                    "Finding where the offset changes"
                )
                .into()
            } else {
                match c.found.load(Relaxed) {
                    1 => t!(
                        "Midiendo la película · 1 punto",
                        "Measuring movie · 1 point"
                    )
                    .into(),
                    n => tf!(
                        "Midiendo la película · {n} puntos",
                        "Measuring movie · {n} points"
                    ),
                }
            };
            let part = ProgressBar::new(c.percent.load(Relaxed).min(100) as f32 / 100.);
            // Lo que quede de la fila, con sitio para Cancelar.
            let width = (ui.available_width() - 72.).clamp(60., 255.);
            bar(ui, part.animate(true), width, &text);
            if ui.button(t!("Cancelar", "Cancel")).clicked() {
                self.end_sweep();
            }
        } else if ui
            .add_enabled(
                self.ready() && self.pending.is_none() && self.preparing.is_none(),
                button(ui, say!("Medir toda la película", "Measure whole movie")),
            )
            .on_hover_text(t!(
                "Mide 10 puntos repartidos y dice si sirve un solo offset",
                "Measures 10 points across the movie and tells you if one offset works"
            ))
            .clicked()
        {
            self.start_sweep();
        }
    }
    /// Detiene la medición y deja lo demás como estaba.
    fn end_sweep(&mut self) {
        if self.sweep.job.take().is_some_and(|j| j.resume) {
            self.cuts.resume();
        }
    }
    fn start_sweep(&mut self) {
        let resume = self.cuts.pause();
        self.message.clear();
        let audio = self
            .slots
            .each_ref()
            .map(|s| s.audio.as_deref().unwrap().clone());
        let files = self
            .slots
            .each_ref()
            .map(|s| (s.path.clone(), s.info.tracks[s.index].clone()));
        let (control, wanted) = (Arc::<Control>::default(), Arc::<Wanted>::default());
        let (tx, rx) = mpsc::channel();
        self.sweep.job = Some(Job {
            control: control.clone(),
            wanted: wanted.clone(),
            source: self.source(),
            resume,
            rx,
        });
        let offset = self.offset;
        thread::spawn(move || {
            let load = |side: usize, audio: &mut Audio, bounds: (f64, f64)| -> Result<()> {
                let (path, track) = &files[side];
                while let Some(ids) = survey::pending(audio, bounds) {
                    let turn = wanted.turn(&control, side, path)?;
                    control.read(side, audio, path, track, ids.clone())?;
                    drop(turn);
                    for i in ids {
                        let b = audio.blocks[i].clone().unwrap();
                        let analysis = Box::new(Analysis::new(&b));
                        let _ = tx.send(Ok(Found::Block(side, i, b, analysis)));
                    }
                }
                Ok(())
            };
            let result = survey::run(audio, &load, &control, offset);
            let _ = tx.send(result.map(Found::Done));
        });
    }
    /// Se llama en cada cuadro, con lo mismo que `schedule` va a pedir.
    pub(super) fn yield_to_view(
        &self,
        needs: Option<[(f64, f64); 2]>,
        visible: [Option<(f64, f64)>; 2],
    ) {
        let Some(job) = &self.sweep.job else { return };
        for (side, (path, ..)) in job.source.iter().enumerate() {
            let waiting = self.slots.iter().enumerate().any(|(i, s)| {
                let missing = |b| s.audio.as_ref().is_some_and(|a| a.missing(b).is_some());
                &s.path == path
                    && s.error.is_empty()
                    && !(i == 1 && self.sub_mode())
                    && [needs.map(|n| n[i]), visible[i], s.manual]
                        .into_iter()
                        .flatten()
                        .any(missing)
            });
            job.wanted.set(side, waiting);
        }
    }
    pub(super) fn poll_sweep(&mut self) {
        let Some(job) = &self.sweep.job else { return };
        if job.source != self.source() {
            self.sweep.job = None;
            return;
        }
        let result = loop {
            match job.rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Err(_) => {
                    break Err(anyhow::anyhow!(say!(
                        "la medición se interrumpió",
                        "the measurement was interrupted"
                    )));
                }
                Ok(Ok(Found::Block(side, i, b, analysis))) => {
                    let s = &mut self.slots[side];
                    if s.pyramids.get(i).is_some_and(Option::is_none) {
                        s.install(i, b, *analysis);
                    }
                }
                Ok(Ok(Found::Done(r))) => break Ok(r),
                Ok(Err(e)) => break Err(e),
            }
        };
        self.end_sweep();
        self.apply_sweep(result);
    }
    fn apply_sweep(&mut self, result: Result<Report>) {
        let fail = |text: Say| Note {
            points: self.points.clone(),
            film: Film {
                kind: Kind::Failed,
                sure: false,
                offset: None,
                text: text.into(),
            },
        };
        let report = match result {
            Ok(r) => r,
            Err(e) => {
                self.sweep.note = Some(fail(say!(
                    "No se pudo medir: {e:#}",
                    "Could not measure: {e:#}"
                )));
                return;
            }
        };
        let mut text = Say::of(|| report.text().to_string());
        if matches!(report.verdict, Verdict::Unclear(_)) && report.points.len() < survey::FEW {
            self.sweep.note = Some(fail(text));
            return;
        }
        let (mut offset, mut fixed) = (self.offset, None);
        let (kind, outcome) = match report.verdict {
            Verdict::Fixed(d) => {
                offset = crate::align::clean(d);
                fixed = Some(d);
                self.confidence = None;
                (Kind::Fixed, None)
            }
            Verdict::Speed(f) => {
                text = Say::of(|| {
                    let name = if report.sure {
                        t!("Velocidad distinta", "Different speed")
                    } else {
                        t!("Parece velocidad distinta", "Looks like a different speed")
                    };
                    let count = report.count();
                    tf!(
                        "{name}: un offset fijo no sirve. {count}",
                        "{name}: a fixed offset will not work. {count}"
                    )
                });
                let unknown = f.suggested_ratio.is_none();
                (Kind::Speed, unknown.then_some(Outcome::Drift.into()))
            }
            Verdict::Cuts(s, rough) => (Kind::Cuts, Some(Outcome::Cuts(s, rough).into())),
            Verdict::Unclear(_) => {
                // El porqué ya va en el veredicto: debajo no se repite.
                let why = say!(
                    "No hay un solo offset que sirva para toda la película",
                    "No single offset works for the whole movie"
                );
                (Kind::Unclear, Some(breaks::Verdict::Unclear(why)))
            }
        };
        let points = report.points;
        let mut cuts = breaks::Cuts::default();
        if let Some(o) = outcome {
            cuts.settle(&points, o);
        }
        let note = Some(Note {
            points: points.clone(),
            film: Film {
                kind,
                sure: report.sure,
                offset: fixed,
                text: text.into(),
            },
        });
        let mut state = State {
            points,
            cuts,
            subs: None,
            note,
        };
        self.history.push(self.offset, offset);
        self.offset = offset;
        self.forget_marks();
        self.swap_state(&mut state);
        self.sweep.marks.push(Mark {
            depth: self.history.depth(),
            undone: false,
            state,
        });
    }
    fn swap_state(&mut self, state: &mut State) {
        // Lo guardado no sigue buscando a escondidas.
        self.cuts.stop();
        std::mem::swap(&mut self.points, &mut state.points);
        std::mem::swap(&mut self.cuts, &mut state.cuts);
        std::mem::swap(&mut self.comparison.cuts, &mut state.subs);
        std::mem::swap(&mut self.sweep.note, &mut state.note);
        if !self.sub_mode() {
            self.comparison.cuts = None;
        }
    }
    // Lo que el historial ya no puede rehacer ni deshacer.
    fn forget_marks(&mut self) {
        let h = &self.history;
        self.sweep
            .marks
            .retain(|m| m.depth > h.dropped && !(m.undone && h.undone.is_empty()));
    }
    /// Antes de un paso del historial.
    pub(super) fn prepare_step(&mut self) {
        self.history.commit(self.offset);
        self.forget_marks();
    }
    /// Tras un paso del historial. Devuelve true si era una medición.
    pub(super) fn step_mark(&mut self, undo: bool) -> bool {
        let depth = self.history.depth() + usize::from(undo);
        let Some(k) = self
            .sweep
            .marks
            .iter()
            .position(|m| m.depth == depth && m.undone != undo)
        else {
            return false;
        };
        let mut state = std::mem::take(&mut self.sweep.marks[k].state);
        self.swap_state(&mut state);
        self.sweep.marks[k].state = state;
        self.sweep.marks[k].undone = undo;
        true
    }
    fn sweep_note(&self) -> Option<&Note> {
        // El veredicto es del audio: con subtítulos en B mandan sus propios avisos.
        self.sweep
            .note
            .as_ref()
            .filter(|note| !self.sweep.busy() && !self.sub_mode() && note.points == self.points)
    }
    /// Veredicto que corresponde a los puntos en pantalla.
    pub(super) fn sweep_verdict(&self) -> Option<&Film> {
        self.sweep_note().map(|note| &note.film)
    }
    /// Muestra ese veredicto y dice cuál es.
    pub(super) fn sweep_results(&self, ui: &mut Ui) -> Option<Kind> {
        let film = self.sweep_verdict()?;
        let look = palette(ui);
        let color = match film.kind {
            Kind::Fixed if film.sure => look.a,
            Kind::Unclear | Kind::Failed => look.error,
            _ => look.b,
        };
        ui.colored_label(color, &*film.text);
        Some(film.kind)
    }
    /// Veredicto que se recuerda junto con los puntos.
    pub(super) fn saved_film(&self) -> Option<&Film> {
        self.sweep
            .note
            .as_ref()
            .filter(|n| n.points == self.points && n.film.kind != Kind::Failed)
            .map(|n| &n.film)
    }
    pub(super) fn restore_film(&mut self, film: Option<Film>) {
        self.sweep.note = film.map(|film| Note {
            points: self.points.clone(),
            film,
        });
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    /// Una medición en curso que no avanza. Dura lo que dure lo devuelto.
    pub fn measuring(app: &mut App) -> Box<dyn std::any::Any> {
        Box::new(fake(app))
    }
    use crate::{align::drift_fit, subs::Segment};
    const MANUAL: [Point; 2] = [(10., 100., None), (50., 101., Some(0.5))];
    fn report(verdict: Verdict, points: &[(f64, f64)]) -> Report {
        Report {
            points: points.iter().map(|p| (p.0, p.1, Some(0.9))).collect(),
            planned: 10,
            agree: points.len(),
            sure: true,
            verdict,
        }
    }
    fn fixed(d: f64) -> Report {
        report(Verdict::Fixed(d), &[(20., d), (100., d), (200., d + 1.)])
    }
    fn cut() -> Report {
        let part = |from, to, offset_ms| Segment {
            from,
            to,
            offset_ms,
            confidence: 0.9,
        };
        report(
            Verdict::Cuts(vec![part(0., 150., 2000.), part(150., 300., 5000.)], false),
            &[(20., 2000.), (100., 2000.), (200., 5000.)],
        )
    }
    fn speed(points: &[(f64, f64)]) -> Report {
        report(Verdict::Speed(drift_fit(points).unwrap()), points)
    }
    fn ready() -> App {
        let mut app = App::default();
        for (s, name) in app.slots.iter_mut().zip(["a.mkv", "b.mkv"]) {
            s.path = name.into();
            s.info.duration = 300.;
            s.info.tracks = (0..2)
                .map(|index| Track {
                    index,
                    ..Default::default()
                })
                .collect();
            s.info.subs.push(Default::default());
            s.audio = Some(Arc::new(Audio::empty(0., 300.)));
            s.pyramids = (0..30).map(|_| None).collect();
        }
        app
    }
    fn manual() -> App {
        let mut app = ready();
        app.offset = 100.;
        app.points = MANUAL.to_vec();
        app
    }
    fn shown(app: &mut App, draw: fn(&mut App, &mut Ui)) -> String {
        let mut out = Context::default().run_ui(Default::default(), |ui| draw(app, ui));
        out.textures_delta.clear();
        format!("{:?}", out.shapes)
    }
    fn text(app: &mut App) -> String {
        shown(app, App::results)
    }
    /// Un trabajo sin hilo: lo que llegue lo manda la prueba.
    fn fake(app: &mut App) -> (mpsc::Sender<Result<Found>>, Arc<Control>) {
        let (tx, rx) = mpsc::channel();
        let control = Arc::<Control>::default();
        app.sweep.job = Some(Job {
            control: control.clone(),
            wanted: Arc::default(),
            source: app.source(),
            resume: false,
            rx,
        });
        (tx, control)
    }
    fn deliver(app: &mut App, r: Report) {
        let (tx, _control) = fake(app);
        tx.send(Ok(Found::Done(r))).unwrap();
        app.poll_sweep();
        assert!(!app.sweep.busy());
        app.sync_cuts();
    }
    #[test]
    fn crear_mkv_respeta_el_veredicto() {
        // Entre doblajes los puntos bailan: sigue siendo un offset fijo y seguro.
        let points = [(20., 500.), (100., 500.), (200., 530.)];
        let mut app = ready();
        deliver(&mut app, report(Verdict::Fixed(500.), &points));
        let v = app.verdict();
        assert!(v.block.is_none() && v.doubts.is_empty(), "{v:?}");
        assert_eq!((v.sync.ms, v.sync.ratio), (500, None));
        // Si después se mueve B, la medición ya no respalda lo que hay en pantalla.
        app.offset = 535.;
        let v = app.verdict();
        assert!(!v.doubts.is_empty() || v.block.is_some(), "{v:?}");
        let mut app = ready();
        let mut r = fixed(500.);
        r.sure = false;
        deliver(&mut app, r);
        assert!(app.verdict().doubts[0].contains("no es segura"));
        let mut app = ready();
        deliver(&mut app, cut());
        assert!(app.verdict().block.unwrap().contains("Con cortes"));
        let _job = fake(&mut app);
        app.cuts = Default::default();
        assert!(app.verdict().block.unwrap().contains("midiendo"));
    }
    #[test]
    fn fijo_se_aplica_deshace_y_rehace() {
        let mut app = manual();
        let view = (app.center, app.span);
        app.confidence = Some(0.5);
        deliver(&mut app, fixed(2500.));
        assert_eq!((app.offset, app.points.len()), (2500., 3));
        assert_eq!((app.confidence, (app.center, app.span)), (None, view));
        let s = text(&mut app);
        assert!(s.contains("Offset fijo: +2500.00 ms. 3 de 10 puntos coinciden"));
        assert!(!s.contains("Offset constante") && s.contains("mkvmerge"));
        app.step_history(true);
        assert_eq!((app.offset, &app.points[..]), (100., &MANUAL[..]));
        assert!(!text(&mut app).contains("Offset fijo"));
        // Lo que se agregue después de deshacer vuelve al deshacer otra vez.
        app.points.push((90., 100., None));
        app.step_history(false);
        assert_eq!((app.offset, app.points.len()), (2500., 3));
        assert!(text(&mut app).contains("Offset fijo"));
        app.step_history(true);
        assert_eq!(app.points[2], (90., 100., None));
        // El paso anterior, el del offset a mano, sigue en su lugar.
        app.step_history(true);
        assert_eq!(app.offset, 0.);
    }
    #[test]
    fn cortes_con_el_mismo_offset_son_un_paso() {
        let mut app = manual();
        let before = Some(say!(
            "El offset cambia: antes",
            "The offset changes: before"
        ));
        app.cuts.recover(&MANUAL, before.clone());
        deliver(&mut app, cut());
        assert_eq!((app.offset, app.points.len()), (100., 3));
        assert!(!app.cuts.busy());
        let s = text(&mut app);
        assert_eq!(s.matches("+2000 ms hasta 00:02:30").count(), 1);
        assert!(!s.contains("mkvmerge") && !s.contains("Buscar el corte"));
        app.step_history(true);
        app.sync_cuts();
        assert_eq!((app.offset, &app.points[..]), (100., &MANUAL[..]));
        assert_eq!(app.cuts.text(), before.as_ref());
        app.step_history(false);
        app.sync_cuts();
        assert_eq!(app.points.len(), 3);
        assert!(app.cuts.text().unwrap().contains("+5000 ms después"));
        assert!(!app.cuts.busy());
    }
    #[test]
    fn velocidad_muestra_el_modelo() {
        let mut app = manual();
        let pal = [(30., 928.8), (150., 5843.9), (270., 10758.9)];
        deliver(&mut app, speed(&pal));
        assert_eq!((app.offset, app.points.len()), (100., 3));
        let s = text(&mut app);
        assert!(s.contains("Velocidad distinta: un offset fijo no sirve. 3 de 10"));
        assert!(s.contains("25/23.976") && s.contains("mkvmerge"));
        // Sin razón conocida tampoco se buscan cortes.
        deliver(&mut app, speed(&[(30., 0.), (150., 60.), (270., 120.)]));
        assert!(!app.cuts.busy());
        assert!(text(&mut app).contains("razón estimada"));
    }
    #[test]
    fn dos_mediciones_seguidas() {
        let mut app = manual();
        deliver(&mut app, fixed(2500.));
        deliver(&mut app, cut());
        deliver(&mut app, fixed(2500.));
        app.step_history(true);
        assert!(text(&mut app).contains("El offset cambia"));
        app.step_history(true);
        assert_eq!((app.offset, app.points[0].1), (2500., 2500.));
        assert!(text(&mut app).contains("Offset fijo"));
        app.step_history(true);
        assert_eq!((app.offset, &app.points[..]), (100., &MANUAL[..]));
        for d in [2500., 2000., 2500.] {
            app.step_history(false);
            assert_eq!((app.offset, app.points[0].1), (2500., d));
        }
        // Al límite del historial las marcas siguen en su paso.
        for i in 0..499 {
            app.history.commit(i as f64);
        }
        app.offset = 498.;
        assert!(app.history.dropped > 0);
        for _ in 0..499 {
            app.step_history(true);
        }
        assert_eq!((app.offset, app.points[0].1), (2500., 2500.));
        app.step_history(true);
        assert_eq!(app.points[0].1, 2000.);
        assert_eq!(app.sweep.marks.len(), 1);
        assert!(app.history.done.is_empty());
    }
    #[test]
    fn un_cambio_nuevo_invalida_el_rehacer() {
        let mut app = manual();
        deliver(&mut app, fixed(2500.));
        app.step_history(true);
        // Queda a la misma profundidad que la medición deshecha.
        app.offset = 140.;
        app.step_history(true);
        assert_eq!((app.offset, &app.points[..]), (100., &MANUAL[..]));
        app.step_history(false);
        assert_eq!((app.offset, &app.points[..]), (140., &MANUAL[..]));
        app.step_history(false);
        assert_eq!((app.offset, app.points.len()), (140., 2));
        assert!(app.sweep.marks.is_empty());
    }
    #[test]
    fn no_se_pudo_medir_conserva_todo() {
        let mut app = manual();
        app.history.commit(100.);
        let few = || {
            let why = say!(
                "solo 2 de 10 puntos son fiables",
                "only 2 of 10 points are reliable"
            );
            report(Verdict::Unclear(why.into()), &[(20., 0.), (90., 9.)])
        };
        deliver(&mut app, few());
        assert_eq!((app.offset, &app.points[..]), (100., &MANUAL[..]));
        assert_eq!(app.history.done.len(), 1);
        let s = text(&mut app);
        assert!(s.contains("No se pudo medir: solo 2 de 10") && s.contains("mkvmerge"));
        app.apply_sweep(Err(anyhow::anyhow!("falló")));
        assert!(text(&mut app).contains("No se pudo medir: falló"));
        assert_eq!((app.history.done.len(), app.points.len()), (1, 2));
        // Con puntos suficientes sí se aplican, y es un paso.
        let points = [(20., 0.), (90., 900.), (200., 300.)];
        deliver(
            &mut app,
            report(Verdict::Unclear(say!("así", "like this").into()), &points),
        );
        assert_eq!((app.offset, app.points.len()), (100., 3));
        assert!(!app.cuts.busy());
        let s = text(&mut app);
        assert!(s.contains("No se pudo medir: así") && s.contains("Buscar el corte"));
        app.step_history(true);
        assert_eq!(app.points, MANUAL);
    }
    #[test]
    fn cancelar_retoma_la_busqueda_de_cortes() {
        for resume in [true, false] {
            let mut app = manual();
            app.cuts.recover(&MANUAL, None);
            let (_tx, control) = fake(&mut app);
            app.sweep.job.as_mut().unwrap().resume = resume;
            app.end_sweep();
            assert!(control.check().is_err() && !app.sweep.busy());
            assert_eq!(app.cuts.waiting(), resume);
            assert_eq!((app.offset, &app.points[..]), (100., &MANUAL[..]));
        }
    }
    #[test]
    fn el_texto_desaparece_al_cambiar_los_puntos() {
        let mut app = manual();
        deliver(&mut app, fixed(2500.));
        let last = app.points.pop().unwrap();
        assert!(!text(&mut app).contains("Offset fijo"));
        app.points.push(last);
        assert!(text(&mut app).contains("Offset fijo"));
        // Y mientras se mide otra vez.
        let (_tx, _control) = fake(&mut app);
        assert!(!text(&mut app).contains("Offset fijo"));
        app.reset();
        assert!(!app.sweep.busy() && app.sweep.note.is_none());
    }
    #[test]
    fn el_texto_largo_cabe_en_un_panel_angosto() {
        let mut app = manual();
        deliver(&mut app, cut());
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400., 700.))),
            ..Default::default()
        };
        let mut width = 0.;
        let ctx = Context::default();
        ctx.run_ui(input, |ui| {
            app.sweep_results(ui);
            width = ui.min_rect().width();
        })
        .textures_delta
        .clear();
        assert!(width > 200. && width <= 400., "{width}");
    }
    #[test]
    fn cambiar_de_pista_o_archivo_detiene() {
        for change in [
            |app: &mut App| app.slots[1].index = 1,
            |app: &mut App| app.slots[0].path = "otro.mkv".into(),
            |app: &mut App| app.slots[1].sub = Some(0),
            App::reset,
        ] {
            let mut app = manual();
            let (tx, control) = fake(&mut app);
            let _ = tx.send(Ok(Found::Done(fixed(2500.))));
            change(&mut app);
            let before = (app.offset, app.points.clone());
            app.poll_sweep();
            assert!(!app.sweep.busy() && control.check().is_err());
            assert_eq!((app.offset, app.points.clone()), before);
            assert!(app.sweep.note.is_none() && app.sweep.marks.is_empty());
        }
    }
    #[test]
    fn el_boton_no_aparece_con_subtitulo() {
        const NAME: &str = "Medir toda la película";
        let mut app = ready();
        assert!(shown(&mut app, App::controls).contains(NAME));
        let (_tx, control) = fake(&mut app);
        control.found.store(4, Relaxed);
        let s = shown(&mut app, App::controls);
        assert!(s.contains("Midiendo la película · 4 puntos") && s.contains("Cancelar"));
        assert!(!s.contains(NAME));
        control.searching.store(true, Relaxed);
        assert!(shown(&mut app, App::controls).contains("Buscando dónde cambia el offset"));
        app.sweep.job = None;
        app.slots[1].sub = Some(0);
        assert!(!shown(&mut app, App::controls).contains(NAME));
    }
    #[test]
    fn la_prioridad_hace_esperar_y_caduca() {
        let path = Path::new("prioridad.mkv");
        let (w, c) = (Wanted::default(), Control::default());
        let start = Instant::now();
        w.set(0, true);
        assert!(w.active(0) && !w.active(1));
        drop(w.turn(&c, 0, path).unwrap());
        assert!(start.elapsed() >= FRESH);
        w.set(0, true);
        w.set(0, false);
        assert!(!w.active(0));
        // Cancelar mientras espera.
        w.set(0, true);
        c.stop();
        let e = w.turn(&c, 0, path).err().unwrap();
        assert_eq!(e.to_string(), "Cancelado");
    }
    #[test]
    fn la_vista_publica_lo_que_le_falta() {
        let mut app = ready();
        let (_tx, _control) = fake(&mut app);
        let check = |app: &App, needs, visible, want: [bool; 2]| {
            app.yield_to_view(needs, visible);
            let w = &app.sweep.job.as_ref().unwrap().wanted;
            assert_eq!([w.active(0), w.active(1)], want);
        };
        let t = (0., 20.);
        check(&app, None, [Some(t), None], [true, false]);
        check(&app, None, [None; 2], [false; 2]);
        check(&app, Some([t; 2]), [None; 2], [true; 2]);
        app.slots[0].error = say!("falló", "failed");
        check(&app, Some([t; 2]), [None; 2], [false, true]);
        app.slots[0].error.clear();
        app.slots[0].all = true;
        check(&app, None, [None; 2], [false; 2]);
        app.slots[1].manual = Some(t);
        check(&app, None, [None; 2], [false, true]);
        // El mismo archivo en ambas ranuras: esperan los dos lados.
        app.slots[1].path = app.slots[0].path.clone();
        let (_tx, _control) = fake(&mut app);
        check(&app, None, [None; 2], [true; 2]);
    }

    fn frame(app: &mut App) {
        for i in 0..2 {
            app.poll_slot(i);
            assert!(app.slots[i].error.is_empty(), "{}", app.slots[i].error);
        }
        app.poll_sweep();
        app.sync_cuts();
        app.schedule();
    }
    fn wait(app: &mut App, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        while !done(app) {
            frame(app);
            assert!(start.elapsed().as_secs() < 120);
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn open(b: &str) -> App {
        // Con más de 180 s a la vista no se pide nada: todo lo leído viene de la medición.
        let mut app = App {
            initial: 200.,
            ..Default::default()
        };
        for (slot, name) in app.slots.iter_mut().zip(["A.mkv", b]) {
            slot.open(Path::new("testdata").join(name), None);
        }
        wait(&mut app, App::ready);
        app
    }
    fn read(app: &App) -> [usize; 2] {
        app.slots.each_ref().map(|s| {
            let blocks = &s.audio.as_ref().unwrap().blocks;
            let ready = s.pyramids.iter().flatten().count();
            assert_eq!(blocks.iter().flatten().count(), ready);
            ready
        })
    }
    fn measure(b: &str) -> App {
        let mut app = open(b);
        let view = (app.center, app.span);
        let start = Instant::now();
        app.start_sweep();
        wait(&mut app, |a| !a.sweep.busy());
        println!("{b}: {:?} · bloques {:?}", start.elapsed(), read(&app));
        println!(
            "{} · {:?}",
            app.sweep.note.as_ref().unwrap().film.text,
            app.points
        );
        assert_eq!((app.center, app.span), view);
        assert!(app.points.len() >= survey::FEW && !app.cuts.busy());
        assert!(read(&app).iter().all(|&n| n > 5));
        app
    }
    #[test]
    #[ignore = "Requiere ffmpeg y testdata"]
    fn mide_un_offset_fijo() {
        let mut app = measure("B1_plus2500.mkv");
        assert!((app.offset - 2500.).abs() < 2., "{}", app.offset);
        assert!(text(&mut app).contains("Offset fijo"));
    }
    #[test]
    #[ignore = "Requiere ffmpeg y testdata"]
    fn mide_una_velocidad() {
        let mut app = measure("B4_pal_drift.mkv");
        assert_eq!(app.offset, 0.);
        let s = text(&mut app);
        assert!(s.contains("Velocidad distinta") && s.contains("25/23.976"));
    }
    #[test]
    #[ignore = "Requiere ffmpeg y generate_cuts.sh"]
    fn mide_un_corte() {
        let mut app = measure("D_corte.mkv");
        assert_eq!(app.offset, 0.);
        assert!(text(&mut app).contains("+2000 ms hasta 00:02:30, +5000 ms después"));
    }
    #[test]
    #[ignore = "Requiere ffmpeg y testdata"]
    fn cancelar_a_mitad() {
        let mut app = open("B2_minus800.mkv");
        app.offset = 100.;
        app.points = MANUAL.to_vec();
        app.start_sweep();
        let control = Arc::downgrade(&app.sweep.job.as_ref().unwrap().control);
        wait(&mut app, |a| read(a).iter().sum::<usize>() > 0);
        assert!(app.sweep.busy());
        // Lo mismo que hace el botón Cancelar.
        app.end_sweep();
        let start = Instant::now();
        while control.strong_count() > 0 {
            assert!(start.elapsed().as_secs() < 10);
            thread::sleep(Duration::from_millis(5));
        }
        frame(&mut app);
        assert_eq!((app.offset, &app.points[..]), (100., &MANUAL[..]));
        assert!(app.sweep.note.is_none() && !app.cuts.busy());
        assert!(app.slots.iter().all(|s| s.job.is_none()));
    }
    #[test]
    #[ignore = "Requiere ffmpeg y testdata"]
    fn la_vista_se_atiende_mientras_mide() {
        let mut app = open("C_dts_plus1000.mkv");
        app.start_sweep();
        wait(&mut app, |a| read(a)[0] > 0);
        // El final no lo lee la medición: solo puede venir de la vista.
        (app.center, app.span) = (294., 4.);
        let last = |a: &App| a.slots[0].audio.as_ref().unwrap().blocks[29].is_some();
        assert!(!last(&app));
        let start = Instant::now();
        wait(&mut app, last);
        println!("vista atendida en {:?}", start.elapsed());
        assert!(app.sweep.busy());
        wait(&mut app, |a| !a.sweep.busy());
        // El codificador DTS agrega 10,67 ms (testdata/README.md).
        assert!((app.offset - 989.33).abs() < 2., "{}", app.offset);
    }
}
