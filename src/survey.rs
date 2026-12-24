//! Mide el offset en puntos repartidos por toda la película y da un solo veredicto.
//! Sin interfaz: la usan la ventana (`sweep.rs`) y `mkv-offset measure-all`.
use crate::{
    align::{Fit, auto_align, drift_fit, needed},
    cuts::{self, Finder, LOW, Outcome, clock},
    decode::{Audio, Progress},
    lang::{Say, say, t, tf},
    probe::{Track, probe},
    subs::{RATIOS, Segment},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    ops::Range,
    path::Path,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    sync::mpsc,
    thread,
    time::Duration,
};

type Point = (f64, f64, Option<f64>);
/// Puntos que se reparten por el tramo común.
pub const COUNT: usize = 10;
/// Con menos puntos fiables no se afirma nada.
pub const FEW: usize = 3;
/// Con menos coincidencias no se da nada por seguro, aunque la película sea corta.
const ENOUGH: usize = 5;
const WINDOW: f64 = 30.;
/// Menos de un fotograma no es un cambio, igual que en `cuts.rs`.
const FRAME: f64 = 40.;
const NEAR: f64 = FRAME / 2.;
/// Lo que más se aparta una velocidad conocida, con algo de holgura.
const SPEED: f64 = 0.045;
/// El segundo punto, cerca del primero, distingue las velocidades conocidas.
const PILOT: f64 = 60.;
/// Una lectura que pasa este tiempo sin avanzar no va a llegar.
const LIMIT: u32 = 60;
/// Bloques de 10 s por proceso: abrir ffmpeg cuesta más que leer un bloque.
const GROUP: usize = 5;
/// Rango en torno a un offset ya conocido. Así B cabe en un grupo.
const TIGHT: f64 = 3.;

/// Avance y cancelación. Cada lado lleva su `Progress`, porque se leen a la vez.
#[derive(Default)]
pub struct Control {
    pub sides: [Progress; 2],
    pub percent: AtomicUsize,
    /// Puntos fiables hasta ahora.
    pub found: AtomicUsize,
    /// Ya se midieron los puntos y se busca dónde cambia el offset.
    pub searching: AtomicBool,
    stalled: AtomicUsize,
}
impl Control {
    pub fn stop(&self) {
        self.sides.iter().for_each(Progress::stop);
    }
    pub fn check(&self) -> Result<()> {
        match self.stalled.load(Relaxed) {
            0 => {}
            n => bail!(say!(
                "la lectura de {} no avanza. El archivo puede estar incompleto o dañado",
                "reading {} is stuck. The file may be incomplete or damaged",
                ["A", "B"][n - 1]
            )),
        }
        ensure!(
            !self.sides.iter().any(|p| p.cancel.load(Relaxed)),
            say!("Cancelado", "Cancelled")
        );
        Ok(())
    }
    /// Lee los bloques `ids`. En un archivo a medio descargar, ffmpeg puede recorrer
    /// decenas de GB vacíos: si no avanza, se corta. Un disco lento sí avanza.
    pub fn read(
        &self,
        side: usize,
        a: &mut Audio,
        path: &Path,
        track: &Track,
        ids: Range<usize>,
    ) -> Result<()> {
        self.check()?;
        let p = &self.sides[side];
        let (done, wait) = mpsc::channel::<()>();
        thread::scope(|s| {
            s.spawn(move || {
                let (mut last, mut idle) = (p.percent.load(Relaxed), 0);
                while wait.recv_timeout(Duration::from_secs(1))
                    == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    let now = p.percent.load(Relaxed);
                    idle = if now == last { idle + 1 } else { 0 };
                    last = now;
                    if idle >= LIMIT {
                        self.stalled.store(side + 1, Relaxed);
                        p.stop();
                        break;
                    }
                }
            });
            let result = a.fill(path, track, ids, p);
            drop(done);
            result
        })
    }
}
/// Primer grupo de bloques seguidos que falta leer en un intervalo.
pub fn pending(a: &Audio, bounds: (f64, f64)) -> Option<Range<usize>> {
    let first = a.missing(bounds)?;
    let end = a.indices(bounds).end.min(first + GROUP);
    let last = (first..end).find(|&i| a.blocks[i].is_some()).unwrap_or(end);
    Some(first..last)
}
/// Asegura que esté leído un intervalo de A (0) o de B (1).
pub type Load<'a> = &'a (dyn Fn(usize, &mut Audio, (f64, f64)) -> Result<()> + Sync);

#[derive(Debug)]
pub enum Verdict {
    Fixed(f64),
    Speed(Fit),
    /// `true` si algún minuto es aproximado.
    Cuts(Vec<Segment>, bool),
    Unclear(Say),
}
#[derive(Debug)]
pub struct Report {
    /// Solo los fiables, en orden.
    pub points: Vec<Point>,
    pub planned: usize,
    /// Cuántos puntos siguen el veredicto.
    pub agree: usize,
    /// Coinciden 5 o más, son más de la mitad y llegan a los dos extremos.
    pub sure: bool,
    pub verdict: Verdict,
}
impl Report {
    fn unclear(planned: usize, points: Vec<Point>, why: Say) -> Self {
        Self {
            points,
            planned,
            agree: 0,
            sure: false,
            verdict: Verdict::Unclear(why),
        }
    }
    /// «9 de 10 puntos coinciden», con la advertencia si son pocos.
    pub fn count(&self) -> String {
        let (n, all) = (self.agree, self.planned);
        if self.sure {
            tf!("{n} de {all} puntos coinciden", "{n} of {all} points match")
        } else if n == all {
            tf!(
                "{n} de {all} puntos coinciden, pero son pocos: revísalo a oído",
                "{n} of {all} points match, but they are few: check it by ear"
            )
        } else {
            tf!(
                "Solo {n} de {all} puntos coinciden y el resto no se pudo comprobar: revísalo a oído en varias partes",
                "Only {n} of {all} points match and the rest could not be checked: check it by ear in several parts"
            )
        }
    }
    pub fn text(&self) -> String {
        let count = self.count();
        let seems = |sure, unsure| if self.sure { sure } else { unsure };
        match &self.verdict {
            Verdict::Fixed(d) => {
                let d = crate::align::clean(*d);
                format!(
                    "{}: {d:+.2} ms. {count}",
                    seems(
                        t!("Offset fijo", "Fixed offset"),
                        t!("Parece offset fijo", "Looks like a fixed offset")
                    )
                )
            }
            Verdict::Speed(f) => tf!(
                "{}: un solo offset no sirve. Usa t_A = t_B × {:.8} {:+.2} ms ({}). {count}",
                "{}: a single offset will not work. Use t_A = t_B × {:.8} {:+.2} ms ({}). {count}",
                seems(
                    t!("Velocidad distinta", "Different speed"),
                    t!("Parece velocidad distinta", "Looks like a different speed")
                ),
                f.r,
                f.d_ms,
                f.suggested_ratio
                    .unwrap_or(t!("razón estimada", "estimated ratio"))
            ),
            Verdict::Cuts(s, rough) => format!(
                "{}{}. {count}",
                cuts::notice(s),
                if *rough {
                    t!(" (minuto aproximado)", " (approximate time)")
                } else {
                    ""
                }
            ),
            Verdict::Unclear(why) => tf!("No se pudo medir: {why}", "Could not measure: {why}"),
        }
    }
    pub fn json(&self) -> Value {
        let (mut offset, mut speed, mut cuts, mut rough) = (None, None, vec![], false);
        let name = match &self.verdict {
            Verdict::Fixed(d) => {
                offset = Some(*d);
                "fixed"
            }
            Verdict::Speed(f) => {
                let (o, p) = f.fraction();
                speed = Some(json!({"r":f.r,"d_ms":f.d_ms,"ms_per_hour":f.ms_per_hour,
                    "suggested_ratio":f.suggested_ratio,"sync_ratio":format!("{o}/{p}")}));
                "speed"
            }
            Verdict::Cuts(s, r) => {
                rough = *r;
                cuts = s
                    .iter()
                    .map(|s| json!({"from":s.from,"to":s.to,"offset_ms":s.offset_ms,"confidence":s.confidence}))
                    .collect();
                "cuts"
            }
            Verdict::Unclear(_) => "unclear",
        };
        let points: Vec<_> = self
            .points
            .iter()
            .map(|p| json!({"at_s":p.0,"offset_ms":p.1,"confidence":p.2}))
            .collect();
        json!({"verdict":name,"sure":self.sure,"text":self.text(),"offset_ms":offset,
            "speed":speed,"cuts":cuts,"cuts_approximate":rough,
            "agree":self.agree,"planned":self.planned,"points":points})
    }
}

// (tiempo de A, offset esperado en ms, rango en s)
type Job = (f64, f64, f64);
type Hit = (f64, f64, f64);
struct Survey<'a> {
    audio: [Audio; 2],
    load: Load<'a>,
    ctl: &'a Control,
    done: usize,
    total: usize,
    /// Fiables, en orden de tiempo.
    hits: Vec<Hit>,
    /// Velocidad conocida que indica el segundo punto. None: no se pudo saber.
    ratio: Option<f64>,
    /// Último tramo que no se pudo leer.
    error: Option<Say>,
}
/// Mide y clasifica. `offset` es el que haya en pantalla: solo orienta la búsqueda.
pub fn run(audio: [Audio; 2], load: Load, ctl: &Control, offset: f64) -> Result<Report> {
    let mut s = Survey {
        audio,
        load,
        ctl,
        done: 0,
        total: COUNT + 2,
        hits: vec![],
        ratio: None,
        error: None,
    };
    let planned = s.grid(offset).len();
    match s.run(offset) {
        // Un archivo que no se deja leer es un resultado, no una falla del programa.
        Err(e) if ctl.stalled.load(Relaxed) > 0 => Ok(Report::unclear(
            planned,
            vec![],
            Say::of(|| format!("{e:#}")),
        )),
        r => r,
    }
}
impl Survey<'_> {
    fn common(&self, offset: f64) -> (f64, f64) {
        let [a, b] = &self.audio;
        let d = offset / 1000.;
        (a.start.max(b.start + d), a.end().min(b.end() + d))
    }
    /// Del 5 al 88 % del tramo común: fuera quedan los logos y los créditos.
    fn grid(&self, offset: f64) -> Vec<f64> {
        let (lo, hi) = self.common(offset);
        let len = hi - lo;
        let n = (len / WINDOW).clamp(0., COUNT as f64) as usize;
        if n < FEW {
            return vec![];
        }
        let from = lo + (len * 0.05).max(WINDOW / 2.);
        let to = hi - (len * 0.12).max(WINDOW / 2.);
        (0..n)
            .map(|i| from + (to - from) * i as f64 / (n - 1) as f64)
            .collect()
    }
    /// Lee A y B a la vez y correlaciona cada punto mientras se lee el siguiente.
    fn batch(&mut self, jobs: &[Job]) -> Result<Vec<Option<Hit>>> {
        self.total = self.total.max(self.done + jobs.len());
        let (load, ctl) = (self.load, self.ctl);
        let [a, b] = &mut self.audio;
        let (done, total) = (&mut self.done, self.total);
        let mut error = None;
        let result = thread::scope(|s| {
            let ready = [a, b].into_iter().enumerate().map(|(side, audio)| {
                let (tx, rx) = mpsc::channel();
                s.spawn(move || {
                    for &(t, d, range) in jobs {
                        let bounds = needed(t, WINDOW, range, d / 1000.)[side];
                        let read = load(side, audio, bounds).map(|()| audio.clone());
                        if tx.send(read).is_err() {
                            break;
                        }
                    }
                });
                rx
            });
            let ready: Vec<_> = ready.collect();
            jobs.iter()
                .map(|&(t, d, range)| {
                    let pair = [&ready[0], &ready[1]].map(|rx| {
                        rx.recv()
                            .with_context(|| say!("Sin lectura", "Nothing was read"))
                    });
                    ctl.check()?;
                    let [a, b] = pair;
                    *done += 1;
                    ctl.percent.fetch_max(100 * *done / (total + 1), Relaxed);
                    let (a, b) = match (a?, b?) {
                        (Ok(a), Ok(b)) => (a, b),
                        // Un tramo ilegible no impide medir los demás.
                        (Err(e), _) | (_, Err(e)) => {
                            error = Some(Say::of(|| format!("{e:#}")));
                            return Ok(None);
                        }
                    };
                    let hit = auto_align(&a, &b, t, WINDOW, range, d / 1000.)
                        .ok()
                        .filter(|m| m.1 >= LOW)
                        .map(|(d, c)| (t, d, c));
                    if hit.is_some() {
                        ctl.found.fetch_add(1, Relaxed);
                    }
                    Ok(hit)
                })
                .collect()
        });
        self.error = error.or(self.error.take());
        result
    }
    fn one(&mut self, job: Job) -> Result<Option<Hit>> {
        Ok(self.batch(&[job])?[0])
    }
    /// Offset esperado en t según el punto fiable más cercano y la velocidad.
    fn guess(&self, t: f64) -> f64 {
        let near = self
            .hits
            .iter()
            .min_by(|x, y| (x.0 - t).abs().total_cmp(&(y.0 - t).abs()));
        near.map_or(0., |h| h.1 + self.slope() * (t - h.0))
    }
    /// Milisegundos que cambia el offset por segundo de A.
    fn slope(&self) -> f64 {
        1000. * (1. - 1. / self.ratio.unwrap_or(1.))
    }
    fn add(&mut self, hits: impl IntoIterator<Item = Hit>) {
        self.hits.extend(hits);
        self.hits.sort_by(|x, y| x.0.total_cmp(&y.0));
        self.ctl.found.store(self.hits.len(), Relaxed);
    }
    fn run(&mut self, offset: f64) -> Result<Report> {
        let start = self.grid(offset);
        if start.is_empty() {
            return Ok(Report::unclear(
                0,
                vec![],
                say!(
                    "A y B casi no tienen tramo en común. Mide un momento con Auto-alinear",
                    "A and B have almost no section in common. Measure one moment with Auto-align"
                ),
            ));
        }
        // Primero un rango que cubra PAL desde el comienzo; después, el máximo.
        let lo = self.common(offset).0;
        let speed = |t: f64| 10. + SPEED * (t - lo);
        let mut tries: Vec<Job> = start
            .iter()
            .take(4)
            .map(|&t| (t, offset, speed(t)))
            .collect();
        tries.extend(
            [1, 4, 7]
                .iter()
                .filter_map(|&i| start.get(i))
                .map(|&t| (t, offset, 300.)),
        );
        let mut best = vec![];
        let mut planned = start.len();
        for job in tries {
            let Some(first) = self.one(job)? else {
                continue;
            };
            self.hits.clear();
            self.add([first]);
            self.pilot(first)?;
            planned = self.spread(first)?;
            if self.hits.len() >= FEW {
                return self.judge(planned);
            }
            // Una coincidencia suelta puede ser música repetida: seguir buscando.
            if self.hits.len() > best.len() {
                best = std::mem::take(&mut self.hits);
            }
        }
        self.hits = best;
        self.few(planned)
    }
    fn few(&mut self, planned: usize) -> Result<Report> {
        let n = self.hits.len();
        let why = match &self.error {
            Some(e) if n == 0 => say!(
                "no se pudo leer el audio. {e}",
                "the audio could not be read. {e}"
            ),
            _ => {
                let found = match n {
                    0 => say!(
                        "ninguno de los {planned} puntos coincide",
                        "none of the {planned} points match"
                    ),
                    1 => say!(
                        "solo 1 de {planned} puntos es fiable",
                        "only 1 of {planned} points is reliable"
                    ),
                    n => say!(
                        "solo {n} de {planned} puntos son fiables",
                        "only {n} of {planned} points are reliable"
                    ),
                };
                say!(
                    "{found}. Comprueba que sean la misma película. Si lo son, prueba con pistas del mismo idioma o busca una escena con música o golpes y usa Auto-alinear",
                    "{found}. Check that they are the same movie. If they are, try tracks in the same language, or find a scene with music or loud hits and use Auto-align"
                )
            }
        };
        Ok(Report::unclear(planned, self.points(), why))
    }
    fn points(&self) -> Vec<Point> {
        self.hits.iter().map(|h| (h.0, h.1, Some(h.2))).collect()
    }
    fn pilot(&mut self, first: Hit) -> Result<()> {
        self.ratio = None;
        let (lo, hi) = self.common(first.1);
        for dt in [PILOT, -PILOT] {
            let t = first.0 + dt;
            if t - WINDOW / 2. < lo || t + WINDOW / 2. > hi {
                continue;
            }
            let Some(second) = self.one((t, first.1, SPEED * PILOT + 1.5))? else {
                continue;
            };
            // Entre dos velocidades conocidas hay 60 ms de diferencia en un minuto.
            self.ratio = RATIOS
                .iter()
                .map(|&(o, p)| o as f64 / p as f64)
                .find(|r| (second.1 - first.1 - 1000. * (1. - 1. / r) * dt).abs() < 10.);
            if self.ratio.is_some() {
                break;
            }
        }
        Ok(())
    }
    /// Mide el resto de los puntos a partir del primero. Devuelve cuántos eran.
    fn spread(&mut self, first: Hit) -> Result<usize> {
        let mut left = self.grid(first.1);
        let planned = left.len();
        // El primero ocupa el lugar del más cercano.
        if let Some(i) = (0..planned).min_by(|&i, &j| {
            (left[i] - first.0)
                .abs()
                .total_cmp(&(left[j] - first.0).abs())
        }) {
            left.remove(i);
        }
        let near = if self.ratio.is_some() { TIGHT } else { 0. };
        // El segundo y el tercer intento se corren un poco, por si era un silencio.
        for (shift, wide) in [(0., near), (40., 30.), (-40., 90.)] {
            self.round(&mut left, shift, wide)?;
        }
        // Un corte de varios minutos deja un extremo entero sin coincidir.
        for tail in [true, false] {
            let edge: Vec<f64> = left
                .iter()
                .copied()
                .filter(|&t| {
                    self.hits
                        .iter()
                        .all(|h| if tail { h.0 < t } else { h.0 > t })
                })
                .collect();
            if edge.len() < 2 || self.hits.len() < 2 {
                continue;
            }
            // El punto más alejado primero: el del medio puede caer en la escena que falta.
            let far = if tail { edge[edge.len() - 1] } else { edge[0] };
            for t in [far, edge[edge.len() / 2]] {
                let Some(hit) = self.one((t, self.guess(t), 300.))? else {
                    continue;
                };
                left.retain(|&x| x != t);
                self.add([hit]);
                self.round(&mut left, 0., TIGHT)?;
                self.round(&mut left, 40., 30.)?;
                break;
            }
        }
        Ok(planned)
    }
    /// Un intento con cada punto pendiente. `wide` = 0: tanto como pueda cambiar la velocidad.
    fn round(&mut self, left: &mut Vec<f64>, shift: f64, wide: f64) -> Result<()> {
        // Un intento corrido no puede caer sobre un punto ya medido: contaría dos veces.
        let half = match self.grid(self.hits.first().map_or(0., |h| h.1))[..] {
            [a, b, ..] => (b - a) / 2.,
            _ => shift.abs(),
        };
        let shift = shift.clamp(-half, half);
        let free: Vec<bool> = left
            .iter()
            .map(|t| {
                shift == 0.
                    || self
                        .hits
                        .iter()
                        .all(|h| (h.0 - t - shift).abs() >= WINDOW * 0.8)
            })
            .collect();
        let jobs: Vec<Job> = left
            .iter()
            .zip(&free)
            .filter(|x| *x.1)
            .map(|(&t, _)| {
                let (before, after) = (
                    self.hits.iter().rfind(|h| h.0 < t),
                    self.hits.iter().find(|h| h.0 > t),
                );
                let away = |h: &Hit| (h.0 - t).abs();
                let range = match (before, after) {
                    // Entre dos puntos que coinciden no se espera un cambio.
                    (Some(x), Some(y))
                        if (y.1 - x.1 - self.slope() * (y.0 - x.0)).abs() < FRAME =>
                    {
                        TIGHT
                    }
                    _ if wide > 0. => wide,
                    (x, y) => {
                        let d = x.map_or(f64::MAX, away).min(y.map_or(f64::MAX, away));
                        TIGHT + SPEED * d
                    }
                };
                (t + shift, self.guess(t + shift), f64::min(range, 300.))
            })
            .collect();
        let hits = self.batch(&jobs)?;
        let mut found = hits.iter().map(Option::is_some);
        let mut free = free.into_iter();
        left.retain(|_| !(free.next().unwrap() && found.next().unwrap()));
        self.add(hits.into_iter().flatten());
        Ok(())
    }
    /// Offset sin el efecto de la velocidad: igual en todos los puntos si no hay cortes.
    fn level(&self, h: &Hit) -> f64 {
        h.1 - self.slope() * h.0
    }
    /// Los puntos que coinciden con la mayoría.
    fn main(&self) -> Vec<bool> {
        let levels: Vec<f64> = self.hits.iter().map(|h| self.level(h)).collect();
        let close = |x: f64| levels.iter().map(move |y| (x - y).abs() < NEAR);
        let best = levels
            .iter()
            .max_by_key(|&&x| close(x).filter(|&v| v).count());
        best.map_or(vec![], |&x| close(x).collect())
    }
    /// Un punto solo que difiere puede ser una escena cambiada o música repetida.
    /// Era lo segundo si a ambos lados vale el offset de la mayoría y, con ventanas más
    /// cortas, el suyo no se confirma.
    fn strays(&mut self) -> Result<()> {
        let main = self.main();
        for i in (1..main.len().saturating_sub(1)).rev() {
            if main[i] || !main[i - 1] || !main[i + 1] {
                continue;
            }
            let (t, base) = (self.hits[i].0, self.hits[i - 1]);
            let own = self.hits[i].1;
            let jobs = [-25., 25.].map(|dt| {
                let x = t + dt;
                (x, base.1 + self.slope() * (x - base.0), 2.)
            });
            let sides = self.batch(&jobs)?;
            if sides
                .iter()
                .zip(jobs)
                .all(|(h, job)| h.is_some_and(|h: Hit| (h.1 - job.1).abs() < NEAR))
                && !self.confirmed(t, own)?
            {
                self.hits.remove(i);
            }
        }
        self.add([]);
        Ok(())
    }
    /// Un offset real vale en las dos mitades de la ventana donde se midió.
    fn confirmed(&self, t: f64, d: f64) -> Result<bool> {
        self.ctl.check()?;
        let [a, b] = &self.audio;
        Ok([-WINDOW / 4., WINDOW / 4.].iter().all(|dt| {
            auto_align(a, b, t + dt, WINDOW / 2., 1., d / 1000.)
                .is_ok_and(|m| m.1 >= LOW && (m.0 - d).abs() < NEAR)
        }))
    }
    fn judge(&mut self, planned: usize) -> Result<Report> {
        self.strays()?;
        if self.hits.len() < FEW {
            return self.few(planned);
        }
        let points = self.points();
        let pairs: Vec<_> = points.iter().map(|p| (p.0, p.1)).collect();
        let fit = drift_fit(&pairs).with_context(|| say!("Puntos repetidos", "Repeated points"))?;
        let mut offsets: Vec<f64> = pairs.iter().map(|p| p.1).collect();
        offsets.sort_by(f64::total_cmp);
        let middle = offsets[offsets.len() / 2];
        let within = |d: f64| offsets.iter().all(|x| (x - middle).abs() < d);
        // Entre doblajes algún punto sale decenas de ms corrido y dos bastan para inventar
        // una velocidad. Decide si son más los que calzan con una constante o con la recta.
        let slope = 1. - 1. / fit.r;
        let line = |t: f64| t * 1000. * slope + fit.d_ms / fit.r;
        let near =
            |f: &dyn Fn(f64) -> f64| pairs.iter().filter(|p| (p.1 - f(p.0)).abs() < 5.).count();
        let flat = near(&|_| middle) >= near(&line);
        let verdict = if within(NEAR) || (within(FRAME) && flat) {
            Verdict::Fixed(middle)
        } else if fit.residual < NEAR && (fit.suggested_ratio.is_some() || !cuts::jumps(&points)) {
            Verdict::Speed(fit)
        } else if !cuts::jumps(&points) {
            Verdict::Unclear(say!(
                "el offset cambia de a poco, pero no a una velocidad constante. Revisa los puntos con «Ir a»",
                "the offset changes gradually, but not at a constant speed. Check the points with \"Go to\""
            ))
        } else {
            self.ctl.searching.store(true, Relaxed);
            self.ctl.percent.store(0, Relaxed);
            let load = self.load;
            let mut load = |side: usize, a: &mut Audio, bounds| load(side, a, bounds);
            let audio = self.audio.clone();
            let found =
                Finder::new(audio, &mut load, &self.ctl.sides[0], &self.ctl.percent).run(&points);
            self.ctl.check()?;
            match found {
                Ok(Outcome::Cuts(s, rough)) => Verdict::Cuts(steady(s, &points), rough),
                Ok(Outcome::Drift) if fit.residual < NEAR => Verdict::Speed(fit),
                Ok(Outcome::Drift) => Verdict::Unclear(say!(
                    "la velocidad no es la misma en toda la película. Fija puntos en cada parte",
                    "the speed is not the same throughout the movie. Add points in each part"
                )),
                Ok(Outcome::Unclear(s)) => Verdict::Unclear(Say::of(|| {
                    s.replacen(
                        t!("El offset", "The offset"),
                        t!("el offset", "the offset"),
                        1,
                    )
                })),
                Err(e) => Verdict::Unclear(say!(
                    "no se pudo buscar el corte. {e:#}",
                    "the cut could not be found. {e:#}"
                )),
            }
        };
        let follows = |&&(t, d, _): &&Point| match &verdict {
            Verdict::Fixed(x) => (d - x).abs() < NEAR,
            Verdict::Speed(_) => true,
            Verdict::Cuts(s, _) => s
                .iter()
                // Una ventana que pisa el corte puede quedar de cualquiera de los dos lados.
                .any(|x| {
                    (x.from - WINDOW / 2. ..=x.to + WINDOW / 2.).contains(&t)
                        && (d - x.offset_ms).abs() < NEAR
                }),
            Verdict::Unclear(_) => false,
        };
        let good: Vec<f64> = points.iter().filter(follows).map(|p| p.0).collect();
        // Si un extremo no coincide, ahí el offset podría ser otro.
        let grid = self.grid(self.hits[0].1);
        let covered = match (&grid[..], &good[..]) {
            ([_, lo, .., hi, _], [a, .., b]) => *a <= lo + 45. && *b >= hi - 45.,
            // Con tan pocos puntos tienen que coincidir todos.
            _ => good.len() == planned,
        };
        let sure = good.len() >= ENOUGH && good.len() * 2 > planned && covered;
        // Dos películas distintas pueden compartir el comienzo. Lo que vale en una parte
        // no se propone para el resto.
        if let (false, Verdict::Fixed(_) | Verdict::Speed(_), [a, .., b], [lo, .., hi]) =
            (sure, &verdict, &good[..], &grid[..])
            && (b - a) * 2. < hi - lo
        {
            let why = say!(
                "solo coincide la parte de {} a {} ({middle:+.0} ms) y el resto no. Pueden ser películas o versiones distintas: usa Auto-alinear en otras partes",
                "only the part from {} to {} matches ({middle:+.0} ms). They may be different movies or versions: use Auto-align in other parts",
                clock(*a),
                clock(*b)
            );
            return Ok(Report::unclear(planned, points, why));
        }
        Ok(Report {
            planned,
            agree: good.len(),
            sure,
            points,
            verdict,
        })
    }
}

/// El offset de cada parte sale de los puntos que quedan enteros dentro de ella: una
/// ventana que pisa el corte da unos milisegundos de más o de menos.
fn steady(mut segments: Vec<Segment>, points: &[Point]) -> Vec<Segment> {
    for s in &mut segments {
        let mut inside: Vec<f64> = points
            .iter()
            .filter(|p| p.0 - WINDOW / 2. >= s.from && p.0 + WINDOW / 2. <= s.to)
            .map(|p| p.1)
            .filter(|d| (d - s.offset_ms).abs() < NEAR)
            .collect();
        inside.sort_by(f64::total_cmp);
        if let Some(d) = inside.get(inside.len() / 2) {
            s.offset_ms = *d;
        }
    }
    segments
}

/// `measure-all A.mkv 0 B.mkv 0`
pub fn cli(args: &[String]) -> Result<()> {
    ensure!(args.len() == 5, "measure-all A.mkv 0 B.mkv 0");
    let start = std::time::Instant::now();
    let open = |path: &str, index: &str| -> Result<(std::path::PathBuf, Track, Audio)> {
        let path = Path::new(path);
        let info = probe(path)?;
        let t = info
            .tracks
            .get(index.parse::<usize>()?)
            .with_context(|| say!("Índice de audio inexistente", "No such audio track"))?;
        let a = Audio::empty(t.start, t.end.unwrap_or(info.duration));
        ensure!(
            a.len > 0,
            say!("Duración de audio desconocida", "Unknown audio duration")
        );
        Ok((path.into(), t.clone(), a))
    };
    let (a, b) = thread::scope(|s| {
        let a = s.spawn(|| open(&args[1], &args[2]));
        let b = open(&args[3], &args[4]);
        (a.join().unwrap(), b)
    });
    let (a, b) = (a.context("A")?, b.context("B")?);
    let audio = [a.2, b.2];
    let source = [(a.0, a.1), (b.0, b.1)];
    let ctl = Control::default();
    let blocks = AtomicUsize::new(0);
    let load = |side: usize, a: &mut Audio, bounds: (f64, f64)| -> Result<()> {
        let (path, track) = &source[side];
        while let Some(ids) = pending(a, bounds) {
            blocks.fetch_add(ids.len(), Relaxed);
            ctl.read(side, a, path, track, ids)?;
        }
        Ok(())
    };
    let mut out = run(audio, &load, &ctl, 0.)?.json();
    out["seconds"] = json!(start.elapsed().as_secs_f64());
    out["audio_read_s"] = json!(blocks.load(Relaxed) * 10);
    println!("{out}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::{self, Lang};
    // Ruido grave, como la voz o la música, con altibajos que cambian cada 0,3 s.
    fn noise(seconds: usize, mut seed: u32) -> Vec<i16> {
        let mut next = || {
            // Sin parecidos a distancia, que el método para doblajes sí reconoce.
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 16) as i16 as f64
        };
        let (mut low, mut gain) = (0., 1.);
        (0..seconds * 8000)
            .map(|i| {
                if i % 2400 == 0 {
                    gain = 0.1 + next().abs() / 32768.;
                }
                low += (next() * gain - low) * 0.2;
                low as i16
            })
            .collect()
    }
    fn cut(x: &[i16], l: f64, h: f64) -> &[i16] {
        &x[(l * 8000.) as usize..(h * 8000.) as usize]
    }
    fn faster(x: &[i16], r: f64) -> Vec<i16> {
        (0..(x.len() as f64 / r) as usize - 2)
            .map(|i| {
                let p = i as f64 * r;
                let (j, f) = (p as usize, p.fract());
                (x[j] as f64 * (1. - f) + x[j + 1] as f64 * f) as i16
            })
            .collect()
    }
    fn audio(pcm: Vec<i16>) -> Audio {
        Audio::new(0., pcm, &Default::default()).unwrap()
    }
    fn measure(a: Vec<i16>, b: Vec<i16>, offset: f64) -> Report {
        let load = |_: usize, _: &mut Audio, _: (f64, f64)| Ok(());
        let r = run([audio(a), audio(b)], &load, &Control::default(), offset).unwrap();
        println!("{} {:?}", r.text(), r.points);
        r
    }
    #[test]
    fn offset_fijo_aunque_sea_grande() {
        let mut r = Report::unclear(10, vec![], Say::default());
        r.verdict = Verdict::Fixed(-0.0004);
        assert!(r.text().contains("offset fijo: +0.00 ms"), "{}", r.text());
        // Mucho más allá del rango inicial, y con tres minutos en silencio.
        let mut a = noise(700, 42);
        a[250 * 8000..450 * 8000].fill(0);
        let b = a[150 * 8000..].to_vec();
        let r = measure(a, b, 0.);
        assert!(matches!(r.verdict, Verdict::Fixed(d) if (d - 150_000.).abs() < 1.));
        assert!(r.sure && r.agree < r.planned && r.agree >= 6, "{r:?}");
        assert!(
            r.text()
                .contains(&format!("{} de 10 puntos coinciden", r.agree))
        );
    }
    #[test]
    fn veredictos_en_ingles() {
        let part = |from, to, offset_ms| Segment {
            from,
            to,
            offset_ms,
            confidence: 0.9,
        };
        let cuts = || vec![part(0., 200., 2000.), part(200., 600., 5000.)];
        let fit = |points: &[(f64, f64)]| Verdict::Speed(drift_fit(points).unwrap());
        let pal = [(30., 928.8), (150., 5843.9), (270., 10758.9)];
        let odd = [(30., 0.), (150., 60.), (270., 120.)];
        for (verdict, sure, agree, start, end) in [
            (
                Verdict::Fixed(2500.),
                true,
                9,
                "Fixed offset: +2500.00 ms. ",
                "9 of 10 points match",
            ),
            (
                Verdict::Fixed(2500.),
                false,
                10,
                "Looks like a fixed offset: ",
                "but they are few: check it by ear",
            ),
            (
                fit(&pal),
                true,
                10,
                "Different speed: a single offset will not work. Use t_A = ",
                "(25/23.976). 10 of 10 points match",
            ),
            (
                fit(&odd),
                false,
                4,
                "Looks like a different speed: ",
                "Only 4 of 10 points match and the rest could not be checked: check it by ear in several parts",
            ),
            (
                Verdict::Cuts(cuts(), false),
                true,
                9,
                "The offset changes: +2000 ms until 00:03:20, ",
                "will not work. 9 of 10 points match",
            ),
            (
                Verdict::Cuts(cuts(), true),
                true,
                9,
                "The offset changes: ",
                "will not work (approximate time). 9 of 10 points match",
            ),
            (
                Verdict::Unclear(say!("así", "like this")),
                false,
                0,
                "Could not measure: ",
                "like this",
            ),
        ] {
            let r = Report {
                points: vec![],
                planned: 10,
                agree,
                sure,
                verdict,
            };
            let text = lang::with(Lang::En, || r.text());
            assert!(text.starts_with(start) && text.ends_with(end), "{text}");
        }
        assert!(matches!(fit(&odd), Verdict::Speed(f) if f.suggested_ratio.is_none()));
    }
    #[test]
    fn velocidad_distinta() {
        let a = noise(500, 42);
        for ratio in [25025. / 24000., 1000. / 1001.] {
            let r = measure(a.clone(), faster(&a, ratio), 0.);
            let Verdict::Speed(f) = r.verdict else {
                panic!("{r:?}")
            };
            assert!((f.r - ratio).abs() < 2e-5 && f.suggested_ratio.is_some());
            assert!(r.sure && r.agree == r.planned);
        }
    }
    #[test]
    fn cortes() {
        let a = noise(600, 42);
        let b = [cut(&a, 2., 200.), cut(&a, 203., 401.), cut(&a, 421., 600.)].concat();
        let r = measure(a, b, 0.);
        let Verdict::Cuts(s, _) = &r.verdict else {
            panic!("{r:?}")
        };
        assert_eq!(s.len(), 3);
        for (s, (to, d)) in s.iter().zip([(200., 2000.), (401., 5000.), (600., 25000.)]) {
            assert!(
                (s.offset_ms - d).abs() < 1. && (s.to - to).abs() <= 1.,
                "{s:?}"
            );
        }
        assert!(r.sure && r.agree + 1 >= r.planned, "{r:?}");
        assert_eq!(r.json()["verdict"], "cuts");
    }
    #[test]
    fn un_corte_de_minutos_deja_un_extremo_lejos() {
        let a = noise(900, 42);
        let b = [cut(&a, 0., 400.), cut(&a, 580., 900.)].concat();
        let r = measure(a, b, 0.);
        assert!(
            matches!(&r.verdict, Verdict::Cuts(s, _) if s.len() == 2 && (s[1].offset_ms - 180_000.).abs() < 1.),
            "{r:?}"
        );
    }
    /// Veredicto de unos puntos dados, con A y B iguales.
    fn judge(offsets: [f64; 10]) -> Report {
        let a = audio(noise(600, 42));
        let load = |_: usize, _: &mut Audio, _: (f64, f64)| Ok(());
        let ctl = Control::default();
        let mut s = Survey {
            audio: [a.clone(), a],
            load: &load,
            ctl: &ctl,
            done: 0,
            total: 12,
            hits: (0..10)
                .map(|i| (30. + 55. * i as f64, offsets[i], 0.8))
                .collect(),
            ratio: Some(1.),
            error: None,
        };
        s.judge(10).unwrap()
    }
    #[test]
    fn puntos_flojos_no_inventan_una_velocidad() {
        // Ochi, inglés contra español: 7 puntos exactos y dos corridos unos 29 ms.
        let [x, y] = [-47.2, -47.2];
        let r = judge([-76.7, -52.2, x, y, x, y, x, y, -18.1, x]);
        assert!(matches!(r.verdict, Verdict::Fixed(d) if d == x), "{r:?}");
        assert!(r.sure && r.agree == 8);
        // Un cambio parejo de 6 ms por punto sí es una velocidad.
        let r = judge(std::array::from_fn(|i| 6. * i as f64));
        assert!(matches!(r.verdict, Verdict::Speed(_)), "{r:?}");
    }
    #[test]
    fn un_punto_suelto_equivocado_se_aparta() {
        // Música repetida: el punto cae en otra vuelta, pero a ambos lados vale el resto.
        let r = judge(std::array::from_fn(|i| if i == 5 { 2500. } else { 0. }));
        assert!(matches!(r.verdict, Verdict::Fixed(d) if d == 0.), "{r:?}");
        assert!(r.sure && r.agree == 9 && r.points.len() == 9);
    }
    #[test]
    fn peliculas_distintas_o_sin_tramo_comun() {
        let r = measure(noise(600, 42), noise(600, 9), 0.);
        assert!(matches!(r.verdict, Verdict::Unclear(_)) && r.points.is_empty());
        assert!(
            r.text()
                .starts_with("No se pudo medir: ninguno de los 10 puntos")
        );
        let x = noise(40, 1);
        let r = measure(x.clone(), x, 0.);
        assert!(r.text().contains("Auto-alinear") && !r.sure);
    }
    #[test]
    fn pocos_puntos_no_son_seguros() {
        // Solo el primer tercio coincide: puede ser otra película con la misma introducción.
        let a = noise(600, 42);
        let b = [cut(&a, 1., 200.), &noise(400, 9)].concat();
        let r = measure(a.clone(), b, 0.);
        assert!(matches!(r.verdict, Verdict::Unclear(_)) && !r.sure, "{r:?}");
        assert!(
            r.points.len() >= FEW && r.text().contains("+1000 ms"),
            "{}",
            r.text()
        );
        // Coincide a trozos de punta a punta: sirve, con la advertencia.
        let mut b = a.clone();
        for (l, h) in [(40, 245), (305, 490)] {
            b[l * 8000..h * 8000].copy_from_slice(&noise(h - l, 9));
        }
        let r = measure(a.clone(), b, 0.);
        assert!(matches!(r.verdict, Verdict::Fixed(_)) && !r.sure, "{r:?}");
        assert!(r.text().starts_with("Parece offset fijo"));
        assert!(r.text().contains(&format!("Solo {} de 10", r.agree)));
        // Un video de dos minutos no da para asegurar nada, aunque todo coincida.
        let x = cut(&a, 0., 120.).to_vec();
        let r = measure(x.clone(), x, 0.);
        assert!(!r.sure && r.agree == r.planned && r.text().contains("pero son pocos"));
    }
    #[test]
    fn una_escena_corrida_no_se_descarta() {
        // 37 s con otro offset y después vuelve al de antes: a los lados todo calza.
        let a = noise(600, 42);
        let b = [
            cut(&a, 0., 233.),
            cut(&a, 230.5, 267.5),
            cut(&a, 270., 600.),
        ]
        .concat();
        let r = measure(a, b, 0.);
        assert!(!matches!(r.verdict, Verdict::Fixed(_)), "{r:?}");
        assert!(r.points.iter().any(|p| (p.1 + 2500.).abs() < 1.), "{r:?}");
    }
    #[test]
    fn cancelar_y_archivos_ilegibles() {
        let empty = || [Audio::empty(0., 600.), Audio::empty(0., 600.)];
        let ctl = Control::default();
        let load = |_: usize, _: &mut Audio, _: (f64, f64)| {
            ctl.stop();
            Ok(())
        };
        let e = run(empty(), &load, &ctl, 0.).unwrap_err();
        assert_eq!(e.to_string(), "Cancelado");
        let load = |side: usize, _: &mut Audio, _: (f64, f64)| {
            ensure!(side == 0, "Audio incompleto");
            Ok(())
        };
        let r = run(empty(), &load, &Control::default(), 0.).unwrap();
        assert!(
            r.text()
                .contains("no se pudo leer el audio. Audio incompleto")
        );
        // Una lectura que no avanza se corta y se explica.
        let ctl = Control::default();
        let load = |side: usize, _: &mut Audio, _: (f64, f64)| {
            if side == 1 {
                ctl.stalled.store(2, Relaxed);
                ctl.sides[1].stop();
            }
            ctl.check()
        };
        let r = run(empty(), &load, &ctl, 0.).unwrap();
        assert!(r.text().contains("la lectura de B no avanza"));
        // Lo ya medido cambia con el idioma.
        lang::with(Lang::En, || {
            assert!(r.text().contains("Could not measure: reading B is stuck"));
        });
    }
}
