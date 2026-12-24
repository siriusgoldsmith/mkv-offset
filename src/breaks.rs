// Cortes en audio: cuándo buscarlos, avance, cancelación y aviso.
use super::*;
use crate::{
    cuts::{self, Finder, Outcome},
    lang::{Say, say, t, tf},
    memory::Point,
};
use captions::Job;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

enum Found {
    Block(usize, usize, Arc<Block>, Box<Analysis>),
    Done(Outcome),
}
pub(super) enum Verdict {
    Cuts(Say),
    Drift,
    Unclear(Say),
}
impl From<Outcome> for Verdict {
    fn from(o: Outcome) -> Self {
        match o {
            Outcome::Cuts(s, rough) => Self::Cuts(Say::of(|| {
                let about = if rough {
                    t!(" (minuto aproximado)", " (approximate time)")
                } else {
                    ""
                };
                format!("{}{about}", cuts::notice(&s))
            })),
            Outcome::Drift => Self::Drift,
            Outcome::Unclear(s) => Self::Unclear(Say::of(|| s.to_string())),
        }
    }
}
#[derive(Default)]
pub(super) struct Cuts {
    // Puntos a los que corresponde lo demás. Si cambian, se vuelve a decidir.
    points: Vec<Point>,
    job: Option<Job<Found>>,
    percent: Arc<AtomicUsize>,
    verdict: Option<Verdict>,
    paused: bool,
}
impl Cuts {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn text(&self) -> Option<&Say> {
        match &self.verdict {
            Some(Verdict::Cuts(s)) => Some(s),
            _ => None,
        }
    }
    pub fn stop(&mut self) {
        self.job = None;
    }
    // Detiene la búsqueda en curso. Devuelve si la había, para retomarla después.
    pub fn pause(&mut self) -> bool {
        let busy = self.job.take().is_some();
        self.paused |= busy;
        busy
    }
    pub fn resume(&mut self) {
        self.paused = false;
    }
    #[cfg(test)]
    pub fn waiting(&self) -> bool {
        self.job.is_none() && self.verdict.is_none() && !self.paused
    }
    // Ya se midió toda la película: no hay nada más que buscar.
    pub fn settle(&mut self, points: &[Point], verdict: Verdict) {
        *self = Self {
            points: points.to_vec(),
            verdict: Some(verdict),
            paused: true,
            ..Default::default()
        };
    }
    /// Ya se comprobó con el audio que estos puntos son velocidad y no un corte.
    pub fn drift(&self, points: &[Point]) -> bool {
        self.points == points && matches!(self.verdict, Some(Verdict::Drift))
    }
    // Lo recuperado no lanza una búsqueda por su cuenta al abrir los archivos.
    pub fn recover(&mut self, points: &[Point], text: Option<Say>) {
        *self = Self {
            points: points.to_vec(),
            verdict: text.map(Verdict::Cuts),
            paused: true,
            ..Default::default()
        };
    }
}
impl App {
    pub(super) fn sync_cuts(&mut self) {
        if self.cuts.points != self.points {
            self.cuts = Cuts {
                points: self.points.clone(),
                ..Default::default()
            };
        }
        if let Some(job) = &self.cuts.job {
            loop {
                match job.rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => break,
                    Ok(Ok(Found::Block(side, i, b, analysis))) => {
                        let s = &mut self.slots[side];
                        if s.pyramids.get(i).is_some_and(Option::is_none) {
                            s.install(i, b, *analysis);
                        }
                        continue;
                    }
                    Ok(Ok(Found::Done(o))) => self.cuts.verdict = Some(o.into()),
                    Ok(Err(e)) => {
                        self.cuts.verdict = Some(Verdict::Unclear(say!(
                            "No se pudo buscar el corte: {e:#}",
                            "Could not find the cut: {e:#}"
                        )))
                    }
                    Err(_) => {}
                }
                self.cuts.job = None;
                break;
            }
        }
        if !self.cuts.busy()
            && self.cuts.verdict.is_none()
            && !self.cuts.paused
            && !self.sweep.busy()
            && !self.sub_mode()
            && self.ready()
            && self.pending.is_none()
            && self.preparing.is_none()
            && cuts::jumps(&self.points)
        {
            self.start_cuts();
        }
    }
    fn start_cuts(&mut self) {
        let points = self.points.clone();
        let audio = self
            .slots
            .each_ref()
            .map(|s| s.audio.as_deref().unwrap().clone());
        let source = self
            .slots
            .each_ref()
            .map(|s| (s.path.clone(), s.info.tracks[s.index].clone()));
        let (job, tx, p) = Job::new();
        self.cuts.job = Some(job);
        self.cuts.percent = Arc::default();
        let percent = self.cuts.percent.clone();
        thread::spawn(move || {
            let mut load = |side: usize, a: &mut Audio, bounds: (f64, f64)| -> Result<()> {
                let (path, track) = &source[side];
                for i in a.indices(bounds) {
                    if a.blocks[i].is_some() {
                        continue;
                    }
                    // Un solo ffmpeg de análisis por archivo, igual que la vista.
                    let _turn = loop {
                        anyhow::ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
                        match Reservation::take(path) {
                            Some(r) => break r,
                            None => thread::sleep(Duration::from_millis(10)),
                        }
                    };
                    a.fill(path, track, i..i + 1, &p)?;
                    let b = a.blocks[i].clone().unwrap();
                    let analysis = Box::new(Analysis::new(&b));
                    let _ = tx.send(Ok(Found::Block(side, i, b, analysis)));
                }
                Ok(())
            };
            let result = Finder::new(audio, &mut load, &p, &percent).run(&points);
            let _ = tx.send(result.map(Found::Done));
        });
    }
    /// Devuelve true si ya explicó por qué los puntos no coinciden.
    pub(super) fn cut_results(&mut self, ui: &mut Ui) -> bool {
        if self.cuts.points != self.points {
            return false;
        }
        if self.cuts.busy() {
            let n = self.cuts.percent.load(Relaxed).min(100);
            ui.colored_label(
                palette(ui).b,
                t!(
                    "Los puntos no siguen una velocidad conocida. Buscando dónde cambia el offset…",
                    "The points don't match a known speed. Finding where the offset changes…"
                ),
            );
            let cancel = line(ui, |ui| {
                let part = ProgressBar::new(n as f32 / 100.).animate(true);
                bar(ui, part, 145., &tf!("{n} %", "{n}%"));
                ui.button(t!("Cancelar", "Cancel")).clicked()
            });
            if cancel {
                self.cuts.job = None;
                self.cuts.paused = true;
            }
            return true;
        }
        let text = match &self.cuts.verdict {
            Some(Verdict::Cuts(s)) => {
                ui.colored_label(palette(ui).b, &**s);
                return true;
            }
            Some(Verdict::Drift) => return false,
            Some(Verdict::Unclear(s)) => &**s,
            None if self.sub_mode() || !cuts::jumps(&self.points) => return false,
            None => t!(
                "Los puntos no siguen una velocidad conocida: puede haber un corte",
                "The points don't match a known speed: there may be a cut"
            ),
        };
        ui.colored_label(palette(ui).b, text);
        let again = !self.sub_mode()
            && self.ready()
            && !self.sweep.busy()
            && ui.button(t!("Buscar el corte", "Find the cut")).clicked();
        if again {
            self.cuts.verdict = None;
            self.start_cuts();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wait(app: &mut App, done: fn(&App) -> bool) {
        let start = std::time::Instant::now();
        while !done(app) {
            for i in 0..2 {
                app.poll_slot(i);
                assert!(app.slots[i].error.is_empty(), "{}", app.slots[i].error);
            }
            app.sync_cuts();
            assert!(start.elapsed().as_secs() < 60);
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn open(b: &str) -> App {
        let mut app = App::default();
        for (slot, name) in app.slots.iter_mut().zip(["A.mkv", b]) {
            slot.open(std::path::Path::new("testdata").join(name), None);
        }
        wait(&mut app, App::ready);
        app
    }
    fn text(app: &mut App) -> String {
        let mut out = Context::default().run_ui(Default::default(), |ui| app.results(ui));
        out.textures_delta.clear();
        format!("{:?}", out.shapes)
    }
    #[test]
    #[ignore = "Requiere ffmpeg y generate_cuts.sh"]
    fn encuentra_el_corte() {
        let mut app = open("D_corte.mkv");
        // Uno medido y otro puesto a mano con 7 ms de error.
        app.points = vec![(20., 2000., Some(0.9)), (280., 5007., None)];
        app.sync_cuts();
        assert!(app.cuts.busy());
        assert!(!text(&mut app).contains("razón estimada"));
        let start = std::time::Instant::now();
        wait(&mut app, |a| !a.cuts.busy());
        let found = app.cuts.text().expect("sin corte").clone();
        let read = app.slots.each_ref().map(|s| {
            let b = &s.audio.as_ref().unwrap().blocks;
            (b.iter().flatten().count(), b.len())
        });
        println!("{found} · {:?} · bloques {read:?}", start.elapsed());
        assert!(found.contains("+2000 ms hasta 00:02:30, +5000 ms después"));
        // Solo lo necesario, y lo leído queda disponible en los carriles.
        assert!(read.iter().all(|(n, all)| *n > 0 && n < all));
        let shown = text(&mut app);
        assert!(shown.contains("El offset cambia") && !shown.contains("razón estimada"));
        // Al cambiar los puntos el aviso deja de valer.
        app.points.pop();
        app.sync_cuts();
        assert!(app.cuts.text().is_none() && !app.cuts.busy());
    }
    #[test]
    #[ignore = "Requiere ffmpeg y generate_cuts.sh"]
    fn cancelar_y_pal() {
        let mut app = open("D_corte.mkv");
        app.points = vec![(20., 2000., Some(0.9)), (280., 5000., Some(0.9))];
        app.sync_cuts();
        let progress = app.cuts.job.is_some();
        app.cuts.stop();
        app.cuts.paused = true;
        app.sync_cuts();
        assert!(progress && !app.cuts.busy());
        assert!(text(&mut app).contains("Buscar el corte"));
        let mut app = open("B4_pal_drift.mkv");
        app.points = [(30., 928.8), (150., 5843.9), (270., 10758.9)]
            .map(|(t, d)| (t, d, Some(0.9)))
            .to_vec();
        app.sync_cuts();
        assert!(!app.cuts.busy());
        assert!(text(&mut app).contains("25/23.976"));
    }
}
