//! Busca dónde cambia el offset de audio entre puntos ya medidos (versiones con cortes).
use crate::{
    align::{auto_align, drift_fit, flatten, needed},
    decode::{Audio, Progress},
    lang::{Say, say, t, tf},
    subs::Segment,
};
use anyhow::{Result, ensure};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

type Point = (f64, f64, Option<f64>);
/// Menos de un fotograma no se trata como corte.
const JUMP: f64 = 40.;
const NEAR: f64 = JUMP / 2.;
/// Por debajo de esto un punto no cuenta ni a favor ni en contra. Medido con películas reales:
/// mismo idioma ≥ 0,55; películas distintas ≤ 0,013; doblajes, 296 de 300 puntos por encima.
pub const LOW: f64 = 0.12;
const WINDOW: f64 = 30.;
/// Cuando el tramo dudoso es así de corto se compara segundo a segundo.
const FINE: f64 = 20.;
/// Con más segundos de duda el minuto se da como aproximado.
const VAGUE: f64 = 1.5;

fn reliable(points: &[Point]) -> Vec<Point> {
    points
        .iter()
        .filter(|p| p.2.is_none_or(|c| c >= LOW))
        .copied()
        .collect()
}
fn differ(p: &[Point]) -> bool {
    p.windows(2).any(|w| (w[1].1 - w[0].1).abs() >= JUMP)
}
fn pairs(p: &[Point]) -> Vec<(f64, f64)> {
    p.iter().map(|p| (p.0, p.1)).collect()
}
fn explained(p: &[Point]) -> bool {
    !differ(p)
        || drift_fit(&pairs(p)).is_some_and(|f| f.suggested_ratio.is_some() && f.residual < NEAR)
}
/// Offsets distintos que ninguna velocidad conocida explica.
pub fn jumps(points: &[Point]) -> bool {
    !explained(&reliable(points))
}
/// Puntos para calcular la velocidad. Si alguno poco fiable impide explicarlos, se aparta.
pub fn fitted(points: &[Point]) -> Vec<(f64, f64)> {
    let firm = reliable(points);
    let (lo, hi) = points
        .iter()
        .fold((f64::MAX, f64::MIN), |(l, h), p| (l.min(p.1), h.max(p.1)));
    // Los dudosos solo valen si confirman: mismo offset, velocidad conocida o no hay otros.
    if hi - lo < 5. || (explained(points) && (firm.is_empty() || differ(points))) {
        pairs(points)
    } else {
        pairs(&firm)
    }
}
#[derive(Debug)]
pub enum Outcome {
    /// `true` si algún minuto es aproximado.
    Cuts(Vec<Segment>, bool),
    /// El offset cambia de a poco: es una velocidad, aunque no sea de las conocidas.
    Drift,
    Unclear(Say),
}
/// Asegura que esté decodificado un intervalo del lado 0 (A) o 1 (B).
pub type Load<'a> = &'a mut dyn FnMut(usize, &mut Audio, (f64, f64)) -> Result<()>;
pub struct Finder<'a> {
    pub audio: [Audio; 2],
    pub load: Load<'a>,
    pub progress: &'a Progress,
    /// Avance aparte: `Progress::percent` lo usa cada decodificación para lo suyo.
    pub percent: &'a AtomicUsize,
    done: f64,
    total: f64,
    rough: bool,
}
// (tiempo del cambio, offset antes, offset después, confianza)
type Change = (f64, f64, f64, f64);
enum Stop {
    Drift,
    Unclear(f64),
}
/// Muestra según su posición en la pista.
type Signal<'a> = &'a dyn Fn(i64) -> f64;
type Found = Result<std::result::Result<(), Stop>>;
fn steps(span: f64) -> f64 {
    (span / FINE).max(1.).log2().ceil() + 1.
}
impl<'a> Finder<'a> {
    pub fn new(
        audio: [Audio; 2],
        load: Load<'a>,
        progress: &'a Progress,
        percent: &'a AtomicUsize,
    ) -> Self {
        Self {
            audio,
            load,
            progress,
            percent,
            done: 0.,
            total: 1.,
            rough: false,
        }
    }
    fn tick(&mut self) -> Result<()> {
        ensure!(
            !self.progress.cancel.load(Relaxed),
            say!("Cancelado", "Cancelled")
        );
        self.done += 1.;
        let percent = 100. * self.done / self.total.max(self.done + 1.);
        // Al aparecer más cortes crece el total: el avance nunca retrocede.
        self.percent.fetch_max(percent as usize, Relaxed);
        Ok(())
    }
    // None = no hay coincidencia clara en ese lugar.
    fn measure(&mut self, t: f64, range: f64, offset: f64) -> Result<Option<(f64, f64)>> {
        self.tick()?;
        let [a, b] = needed(t, WINDOW, range, offset / 1000.);
        (self.load)(0, &mut self.audio[0], a)?;
        (self.load)(1, &mut self.audio[1], b)?;
        let [a, b] = &self.audio;
        Ok(auto_align(a, b, t, WINDOW, range, offset / 1000.)
            .ok()
            .filter(|m| m.1 >= LOW))
    }
    pub fn run(&mut self, points: &[Point]) -> Result<Outcome> {
        let points = reliable(points);
        self.total = points.len() as f64
            + points
                .windows(2)
                .filter(|w| (w[1].1 - w[0].1).abs() >= JUMP)
                .map(|w| steps(w[1].0 - w[0].0))
                .sum::<f64>();
        // Los puntos puestos a mano se comprueban antes de fiarse de ellos.
        let mut firm: Vec<(f64, f64, f64)> = vec![];
        for (i, &(t, d, c)) in points.iter().enumerate() {
            // Lejos de un cambio no hace falta leer nada.
            let near = points[i.saturating_sub(1)..(i + 2).min(points.len())]
                .iter()
                .any(|p| (p.1 - d).abs() >= JUMP);
            firm.push(match c.or((!near).then_some(1.)) {
                Some(c) => (t, d, c),
                None => match self.measure(t, 1., d)? {
                    Some((d, c)) => (t, d, c),
                    None => {
                        return Ok(Outcome::Unclear(say!(
                            "El punto de {} no coincide con el audio: mídelo con Auto-alinear",
                            "The point at {} does not match the audio: measure it with Auto-align",
                            clock(t)
                        )));
                    }
                },
            });
        }
        let mut changes = vec![];
        let mut drift = false;
        for w in firm.windows(2) {
            if (w[1].1 - w[0].1).abs() < JUMP {
                continue;
            }
            match self.split(w[0], w[1], 0, &mut changes)? {
                Ok(()) => {}
                Err(Stop::Drift) => drift = true,
                Err(Stop::Unclear(t)) => {
                    return Ok(Outcome::Unclear(say!(
                        "El offset cambia entre los puntos, pero cerca de {} no hay coincidencia clara: fija más puntos por ahí",
                        "The offset changes between the points, but there is no clear match near {}: add more points there",
                        clock(t)
                    )));
                }
            }
        }
        if drift && !changes.is_empty() {
            return Ok(Outcome::Unclear(say!(
                "Cambian la velocidad y el offset a la vez: fija más puntos en cada parte",
                "Both the speed and the offset change: add more points in each part"
            )));
        }
        if changes.is_empty() {
            return Ok(if drift {
                Outcome::Drift
            } else {
                Outcome::Unclear(say!(
                    "Los puntos difieren, pero no se encontró un corte: mídelos de nuevo con Auto-alinear",
                    "The points differ, but no cut was found: measure them again with Auto-align"
                ))
            });
        }
        let confidence = firm.iter().map(|p| p.2).fold(1., f64::min);
        let mut from = self.audio[0].start;
        let mut list: Vec<_> = changes
            .iter()
            .map(|&(to, offset_ms, _, c)| Segment {
                from: std::mem::replace(&mut from, to),
                to,
                offset_ms,
                confidence: confidence.min(c),
            })
            .collect();
        list.push(Segment {
            from,
            to: self.audio[0].end(),
            offset_ms: changes.last().unwrap().2,
            confidence,
        });
        Ok(Outcome::Cuts(list, self.rough))
    }
    // Bisección: el offset de la mitad es el de un lado, el del otro o uno intermedio.
    fn split(
        &mut self,
        mut lo: (f64, f64, f64),
        mut hi: (f64, f64, f64),
        depth: usize,
        out: &mut Vec<Change>,
    ) -> Found {
        let long = (hi.1 - lo.1) / 1000. > WINDOW && self.outside(&mut lo, &mut hi)?;
        while !long && hi.0 - lo.0 > FINE {
            let range = (hi.1 - lo.1).abs() / 2000. + 2.;
            if range > 300. || depth > 8 {
                return Ok(Err(Stop::Unclear((lo.0 + hi.0) / 2.)));
            }
            let mut found = None;
            // Una escena callada en la mitad no debe frustrar la búsqueda.
            for k in [0.5, 0.38, 0.62, 0.25, 0.75] {
                let t = lo.0 + (hi.0 - lo.0) * k;
                if let Some((d, c)) = self.measure(t, range, (lo.1 + hi.1) / 2.)? {
                    found = Some((t, d, c));
                    break;
                }
            }
            let Some((t, d, c)) = found else {
                if hi.0 - lo.0 <= 3. * WINDOW {
                    break;
                }
                return Ok(Err(Stop::Unclear((lo.0 + hi.0) / 2.)));
            };
            // Una ventana que pisa el corte reconoce el lado, pero su offset sale unos ms
            // corrido y con menos confianza: ahí se conserva el que ya se tenía.
            let keep = |old: (f64, f64, f64)| {
                if c < 0.7 * old.2 {
                    (t, old.1, old.2)
                } else {
                    (t, d, c)
                }
            };
            if (d - lo.1).abs() < NEAR {
                lo = keep(lo);
            } else if (d - hi.1).abs() < NEAR {
                hi = keep(hi);
            } else {
                let line = |t: f64| lo.1 + (hi.1 - lo.1) * (t - lo.0) / (hi.0 - lo.0);
                let slack = NEAR + (hi.1 - lo.1).abs() * 0.01;
                if (d - line(t)).abs() < slack {
                    let q = (lo.0 + t) / 2.;
                    let range = (d - lo.1).abs() / 2000. + 2.;
                    if self
                        .measure(q, range, (lo.1 + d) / 2.)?
                        .is_some_and(|(d, _)| (d - line(q)).abs() < slack)
                    {
                        return Ok(Err(Stop::Drift));
                    }
                }
                self.total += steps(hi.0 - lo.0);
                for (a, b) in [(lo, (t, d, c)), ((t, d, c), hi)] {
                    if let Err(e) = self.split(a, b, depth + 1, out)? {
                        return Ok(Err(e));
                    }
                }
                return Ok(Ok(()));
            }
        }
        // Lo que quedaba se fue acercando de a poco: no hay salto.
        if (hi.1 - lo.1).abs() < JUMP * 0.75 {
            return Ok(Err(Stop::Drift));
        }
        let skip = if long { (hi.1 - lo.1) / 1000. } else { 0. };
        hi.0 -= skip;
        // La ventana ve a media distancia, así que el corte puede estar algo afuera, también
        // de los puntos de partida.
        let area = (
            (lo.0 - WINDOW / 2.).max(self.audio[0].start),
            (hi.0 + WINDOW / 2.).min(self.audio[0].end() - skip),
        );
        let middle = (lo.0 + hi.0) / 2.;
        let t = match self.locate(area, lo.1, hi.1, skip)? {
            Some((t, sure)) => {
                self.rough |= !sure;
                t
            }
            None if hi.0 - lo.0 > FINE => return Ok(Err(Stop::Unclear(middle))),
            None => {
                self.rough = true;
                middle
            }
        };
        out.push((t, lo.1, hi.1, lo.2.min(hi.2)));
        Ok(Ok(()))
    }
    // A trae una escena larga que B no tiene. Dentro de ella nada coincide, así que se acota
    // por fuera, en el tiempo de B. false: hay algo más que esa escena, o no está claro.
    fn outside(&mut self, lo: &mut (f64, f64, f64), hi: &mut (f64, f64, f64)) -> Result<bool> {
        let extra = (hi.1 - lo.1) / 1000.;
        // Sin esa escena queda lo que avanza B entre los dos puntos: nunca hacia atrás. Pero
        // cada punto puede caer hasta media ventana dentro de ella y aun así reconocer su lado.
        if hi.0 - lo.0 <= extra - WINDOW {
            return Ok(false);
        }
        self.total += steps(hi.0 - lo.0 - extra);
        'search: while hi.0 - lo.0 - extra > FINE {
            for k in [0.5, 0.38, 0.62, 0.25, 0.75] {
                let t = lo.0 + (hi.0 - lo.0 - extra) * k;
                for (t, side) in [(t, &mut *lo), (t + extra, &mut *hi)] {
                    if self
                        .measure(t, 2., side.1)?
                        .is_some_and(|m| (m.0 - side.1).abs() < NEAR)
                    {
                        side.0 = t;
                        continue 'search;
                    }
                }
            }
            return Ok(false);
        }
        Ok(true)
    }
    // Con los dos offsets sabidos, el corte es donde deja de calzar uno y empieza el otro.
    // `skip`: lo que dura la escena de más, para comparar justo antes y justo después de ella.
    // `false` = minuto aproximado.
    fn locate(
        &mut self,
        (lo, hi): (f64, f64),
        before: f64,
        after: f64,
        skip: f64,
    ) -> Result<Option<(f64, bool)>> {
        self.tick()?;
        let shifts = [before / 1000., after / 1000.];
        let skips = [0., skip];
        let a = skips.map(|k| (lo + k - 1., hi + k + 1.));
        let b = [0, 1].map(|j| (a[j].0 - shifts[j], a[j].1 - shifts[j]));
        for (a, b) in a.into_iter().zip(b) {
            (self.load)(0, &mut self.audio[0], a)?;
            (self.load)(1, &mut self.audio[1], b)?;
        }
        let [x, y] = &self.audio;
        let raw = |x: &Audio, i: i64| {
            usize::try_from(i)
                .ok()
                .and_then(|i| x.pcm(i))
                .unwrap_or_default() as f64
        };
        let (ra, rb) = (|i| raw(x, i), |i| raw(y, i));
        let first = self.boundary((lo, hi), shifts, skips, 0.05, [[&ra, &rb], [&ra, &rb]]);
        if first.is_some_and(|x| x.1) {
            return Ok(first);
        }
        // Entre doblajes la voz lo tapa: lo mismo con el espectro y el nivel igualados.
        let flat = |x: &Audio, (l, h): (f64, f64)| {
            let at = |t: f64| ((t - x.start) * 8000.).round().clamp(0., x.len as f64) as usize;
            let part: Vec<_> = (at(l)..at(h)).map(|i| raw(x, i as i64) as f32).collect();
            (at(l) as i64, flatten(&part))
        };
        // Por 100 para que el umbral de silencio de `likeness` siga valiendo.
        let get = |(first, x): &(i64, Vec<f32>), i: i64| {
            usize::try_from(i - first)
                .ok()
                .and_then(|i| x.get(i))
                .map_or(0., |v| *v as f64 * 100.)
        };
        let [fa, fb] = a.map(|a| flat(x, a));
        let [fc, fd] = b.map(|b| flat(y, b));
        let flat: [[Signal; 2]; 2] = [
            [&|i| get(&fa, i), &|i| get(&fc, i)],
            [&|i| get(&fb, i), &|i| get(&fd, i)],
        ];
        let second = self.boundary((lo, hi), shifts, skips, 0.02, flat);
        Ok(second.filter(|x| x.1).or(first).or(second))
    }
    // `gap` = cuánto debe ganar, de media, cada offset en su lado. `signals` = A y B para
    // comparar con el offset de antes y con el de después.
    fn boundary(
        &self,
        (lo, hi): (f64, f64),
        shifts: [f64; 2],
        skips: [f64; 2],
        gap: f64,
        signals: [[Signal; 2]; 2],
    ) -> Option<(f64, bool)> {
        const HOP: f64 = 0.25;
        let n = ((hi - lo) / HOP) as usize;
        let score: Vec<[f64; 2]> = (0..n)
            .map(|i| {
                let t = lo + (i as f64 + 0.5) * HOP;
                [0, 1].map(|j| {
                    let [a, b] = signals[j];
                    self.likeness(t + skips[j], shifts[j], a, b)
                })
            })
            .collect();
        let mut sum = 0.;
        let sums: Vec<f64> = std::iter::once(0.)
            .chain(score.iter().map(|[x, y]| {
                sum += x - y;
                sum
            }))
            .collect();
        let top = sums.iter().copied().fold(f64::MIN, f64::max);
        // Si A trae material de más, nada calza ahí: quedarse con el comienzo del hueco.
        let near = |v: &f64| *v >= top - 8. * gap;
        let k = sums.iter().position(near).unwrap_or(0);
        // El otro extremo menos lo que le falta a B debe dar el mismo comienzo.
        let end = sums.iter().rposition(near).unwrap_or(n) as f64;
        // Lo que ya se saltó no cuenta.
        let other = end - (shifts[1] - shifts[0] - skips[1]).max(0.) / HOP;
        let mean =
            |s: &[[f64; 2]], j: usize| s.iter().map(|x| x[j]).sum::<f64>() / s.len().max(1) as f64;
        let (x, y) = score.split_at(k);
        let clear = (x.is_empty() || mean(x, 0) > mean(x, 1) + gap)
            && (y.is_empty() || mean(y, 1) > mean(y, 0) + gap);
        let sure = (k as f64 - other).abs() * HOP <= VAGUE;
        let t = lo + (k as f64 + other) / 2. * HOP;
        clear.then_some((t.clamp(lo, hi), sure))
    }
    // Correlación de 1 s alrededor de t, tolerando ±1 ms.
    fn likeness(&self, t: f64, offset: f64, a: Signal, b: Signal) -> f64 {
        let index = |x: &Audio, t: f64| ((t - 0.5 - x.start) * 8000.).round() as i64;
        let (i, j) = (index(&self.audio[0], t), index(&self.audio[1], t - offset));
        let x: Vec<f64> = (0..8000).map(|k| a(i + k)).collect();
        let y: Vec<f64> = (-8..8008).map(|k| b(j + k)).collect();
        let e = x.iter().map(|v| v * v).sum::<f64>();
        let f = y.iter().map(|v| v * v).sum::<f64>();
        if e < 8000. || f < 8000. {
            return 0.;
        }
        y.windows(8000)
            .map(|w| w.iter().zip(&x).map(|(p, q)| p * q).sum::<f64>())
            .fold(0., f64::max)
            / (e * f).sqrt()
    }
}
pub fn clock(t: f64) -> String {
    let s = t.max(0.).round() as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
/// Aviso común a los cortes de audio y de subtítulos.
pub fn notice(segments: &[Segment]) -> String {
    let parts = segments
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let time = if i + 1 == segments.len() {
                t!("después", "after that").to_owned()
            } else {
                tf!("hasta {}", "until {}", clock(s.to))
            };
            format!("{:+.0} ms {time}", s.offset_ms)
        })
        .collect::<Vec<_>>()
        .join(", ");
    tf!(
        "El offset cambia: {parts}. Son versiones con cortes distintos: un solo offset no sirve",
        "The offset changes: {parts}. The versions have different cuts: a single offset will not work"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::{self, Lang};
    fn noise(seconds: usize, mut seed: u32) -> Vec<i16> {
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as i16 as i32
        };
        (0..seconds * 8000)
            .map(|i| (next() / (2 + (i as i32 / 2700 * 7) % 11)) as i16)
            .collect()
    }
    fn audio(pcm: Vec<i16>) -> Audio {
        Audio::new(0., pcm, &Default::default()).unwrap()
    }
    fn search(a: &Audio, b: &Audio, points: &[Point]) -> (Outcome, usize) {
        let mut calls = 0;
        let mut load = |_: usize, _: &mut Audio, _: (f64, f64)| -> Result<()> {
            calls += 1;
            Ok(())
        };
        let p = Progress::default();
        let out = Finder::new([a.clone(), b.clone()], &mut load, &p, &Default::default())
            .run(points)
            .unwrap();
        (out, calls)
    }
    fn cut(x: &[i16], l: f64, h: f64) -> &[i16] {
        &x[(l * 8000.) as usize..(h * 8000.) as usize]
    }
    #[test]
    fn suspicion() {
        let p = |v: &[(f64, f64)], c| v.iter().map(|x| (x.0, x.1, c)).collect::<Vec<_>>();
        let good = Some(0.9);
        assert!(jumps(&p(&[(60., 2000.), (900., 5000.)], good)));
        assert!(jumps(&p(&[(60., 2000.), (900., 5000.)], None)));
        assert!(!jumps(&p(&[(60., 2000.), (900., 2010.)], good)));
        // PAL, aun con unos ms de error en cada punto.
        let pal = [(30., 928.8), (150., 5845.), (270., 10757.)];
        assert!(!jumps(&p(&pal, good)));
        assert!(!jumps(&p(&[(60., 2000.), (900., 5000.)], Some(0.05))));
        let mut mixed = p(&[(60., 2000.), (900., 2001.)], good);
        mixed.push((1500., 7300., Some(0.04)));
        assert!(!jumps(&mixed));
        assert_eq!(fitted(&mixed), [(60., 2000.), (900., 2001.)]);
        assert_eq!(fitted(&[(60., 0., good), (900., 30., Some(0.05))]).len(), 1);
        // Entre doblajes la confianza es baja, pero si coinciden siguen sirviendo.
        assert_eq!(
            fitted(&p(&[(60., -930.), (900., -931.)], Some(0.05))).len(),
            2
        );
    }
    #[test]
    fn two_cuts_between_two_points() {
        // A trae 3 s de más en 200 s, y B 1 s de más en 401 s de A.
        let a = noise(600, 42);
        let extra = noise(1, 7);
        let b = [
            cut(&a, 2., 200.),
            cut(&a, 203., 401.),
            &extra[..],
            cut(&a, 401., 600.),
        ]
        .concat();
        let (a, b) = (audio(a), audio(b));
        let (out, calls) = search(&a, &b, &[(30., 2000., Some(0.9)), (570., 4000., None)]);
        let Outcome::Cuts(s, false) = out else {
            panic!("{out:?}")
        };
        println!("{s:?} {calls}");
        assert_eq!(s.len(), 3);
        for (s, (to, d)) in s.iter().zip([(200., 2000.), (401., 5000.), (600., 4000.)]) {
            assert!(
                (s.offset_ms - d).abs() < 1. && (s.to - to).abs() <= 1.,
                "{s:?}"
            );
        }
        assert!(
            notice(&s)
                .contains("+2000 ms hasta 00:03:20, +5000 ms hasta 00:06:41, +4000 ms después")
        );
    }
    #[test]
    fn notice_in_english() {
        let part = |from, to, offset_ms| Segment {
            from,
            to,
            offset_ms,
            confidence: 0.9,
        };
        let s = [part(0., 200., 2000.), part(200., 600., -5000.)];
        assert_eq!(
            lang::with(Lang::En, || notice(&s)),
            "The offset changes: +2000 ms until 00:03:20, -5000 ms after that. The versions have different cuts: a single offset will not work"
        );
    }
    #[test]
    fn cut_between_dubs() {
        use crate::align::tests::{dub, effects};
        // A trae 2 s de más en 41 s.
        let fx = effects(80., 1);
        let short = [&fx[..41 * 8000], &fx[43 * 8000..]].concat();
        let (a, b) = (dub(&fx, 2, 4., 500.), dub(&short, 3, 4., 300.));
        let (out, _) = search(&a, &b, &[(20., 0., Some(0.9)), (62., 2000., Some(0.9))]);
        let Outcome::Cuts(s, false) = out else {
            panic!("{out:?}")
        };
        println!("{s:?}");
        assert!(s.len() == 2 && (s[0].to - 41.).abs() <= 1.5, "{s:?}");
    }
    #[test]
    fn long_scene_missing_in_b() {
        let a = noise(900, 42);
        let b = [cut(&a, 0., 400.), cut(&a, 580., 900.)].concat();
        let (a, b) = (audio(a), audio(b));
        let good = Some(0.9);
        let (out, calls) = search(&a, &b, &[(100., 0., good), (850., 180_000., good)]);
        let Outcome::Cuts(s, false) = out else {
            panic!("{out:?}")
        };
        println!("{s:?} {calls}");
        assert!(s.len() == 2 && (s[0].to - 400.).abs() <= 1.);
        // Los dos puntos caen dentro de la escena que falta, cerca de sus bordes.
        let (out, _) = search(&a, &b, &[(408., 0., good), (570., 180_000., good)]);
        assert!(matches!(out, Outcome::Cuts(s, _) if s.len() == 2 && (s[0].to - 400.).abs() <= 1.));
        // Al revés: B trae la escena de más.
        let (out, _) = search(&b, &a, &[(100., 0., good), (650., -180_000., good)]);
        assert!(matches!(out, Outcome::Cuts(s, _) if s.len() == 2 && (s[0].to - 400.).abs() <= 1.));
    }
    #[test]
    fn unknown_drift_is_not_a_cut() {
        // B va 0,03 % más rápido: 180 ms en 10 min, sin saltos ni razón conocida.
        // Ruido grave, como la voz o la música: el blanco no tolera ni 1 ms de deriva.
        let mut s = 0.;
        let a: Vec<i16> = noise(600, 42)
            .into_iter()
            .map(|v| {
                s += (v as f64 - s) * 0.1;
                (s * 3.) as i16
            })
            .collect();
        let b: Vec<i16> = (0..(a.len() as f64 / 1.0003) as usize - 2)
            .map(|i| {
                let p = i as f64 * 1.0003;
                let (j, f) = (p as usize, p.fract());
                (a[j] as f64 * (1. - f) + a[j + 1] as f64 * f) as i16
            })
            .collect();
        let (a, b) = (audio(a), audio(b));
        let points = [(40., 12., Some(0.9)), (560., 168., Some(0.9))];
        assert!(jumps(&points));
        let (out, _) = search(&a, &b, &points);
        assert!(matches!(out, Outcome::Drift), "{out:?}");
    }
    #[test]
    fn unrelated_audio_is_unclear() {
        let (a, b) = (audio(noise(300, 42)), audio(noise(300, 9)));
        for points in [
            [(40., 0., None), (260., 3000., None)],
            [(40., 0., Some(0.3)), (260., 3000., Some(0.3))],
        ] {
            let (out, _) = search(&a, &b, &points);
            assert!(matches!(out, Outcome::Unclear(_)), "{out:?}");
        }
    }
    #[test]
    fn cancels() {
        let x = audio(noise(60, 1));
        let p = Progress::default();
        p.stop();
        let mut load = |_: usize, _: &mut Audio, _: (f64, f64)| -> Result<()> { Ok(()) };
        let points = [(10., 0., None), (50., 3000., None)];
        assert!(
            Finder::new([x.clone(), x], &mut load, &p, &Default::default())
                .run(&points)
                .is_err()
        );
    }
}
