use crate::{
    decode::Audio,
    lang::{say, t},
    spectrogram::Plan,
};
use anyhow::{Result, ensure};
use num_complex::Complex32;
use rayon::prelude::*;
use serde::Serialize;
use std::ops::Range;
const HZ: f64 = 8000.;
/// Con esta confianza el método para el mismo idioma basta.
const SURE: f64 = 0.5;
/// Tope si los dos métodos no coinciden: por debajo de lo que `cuts` da por fiable.
const DOUBT: f64 = 0.1;
/// Desfases mínimos a cada lado para medir el ruido: 5 s.
const NOISE: usize = 40000;
/// Altura con la que una velocidad equivocada ya no puede competir.
const CLEAR: f64 = 2.5;
const SPEEDS: [f64; 7] = [
    1.,
    1.001,
    1. / 1.001,
    25025. / 24000.,
    24000. / 25025.,
    25. / 24.,
    24. / 25.,
];
const RATES: [(&str, i64, i64); 6] = [
    ("25/23.976", 25025, 24000),
    ("23.976/25", 24000, 25025),
    ("24/23.976 o 30/29.97", 1001, 1000),
    ("23.976/24 o 29.97/30", 1000, 1001),
    ("25/24", 25, 24),
    ("24/25", 24, 25),
];
#[derive(Serialize, Clone, Copy, Debug)]
pub struct Fit {
    pub r: f64,
    pub d_ms: f64,
    pub ms_per_hour: f64,
    pub suggested_ratio: Option<&'static str>,
    #[serde(skip)]
    pub residual: f64,
}
impl Fit {
    pub fn fraction(self) -> (i64, i64) {
        RATES
            .iter()
            .find(|x| Some(x.0) == self.suggested_ratio)
            .map(|x| (x.1, x.2))
            .unwrap_or(((self.r * 1e9).round() as i64, 1_000_000_000))
    }
    /// Para mostrar: algunas razones conocidas son dos, «24/23.976 o 30/29.97».
    pub fn ratio(self) -> String {
        match self.suggested_ratio {
            Some(s) => s.replace(" o ", t!(" o ", " or ")),
            None => t!("razón estimada", "estimated ratio").into(),
        }
    }
}
pub fn drift_fit(points: &[(f64, f64)]) -> Option<Fit> {
    if points.len() < 2 {
        return None;
    }
    // Regresión en tiempo de B, en milisegundos.
    let n = points.len() as f64;
    let x = points.iter().map(|(a, d)| a * 1000. - d).sum::<f64>() / n;
    let y = points.iter().map(|p| p.1).sum::<f64>() / n;
    let (mut xx, mut xy) = (0., 0.);
    for &(a, d) in points {
        let b = a * 1000. - d - x;
        xx += b * b;
        xy += b * (d - y);
    }
    if xx < 1e-8 {
        return None;
    }
    let slope = xy / xx;
    let r = 1. + slope;
    let d_ms = y - slope * x;
    let residual = points
        .iter()
        .map(|&(a, d)| (d - d_ms - slope * (a * 1000. - d)).abs())
        .fold(0., f64::max);
    Some(Fit {
        r,
        d_ms,
        residual,
        ms_per_hour: slope * 3600000.,
        suggested_ratio: RATES
            .iter()
            .find(|x| (r - x.1 as f64 / x.2 as f64).abs() < 0.00005)
            .map(|x| x.0),
    })
}
fn envelope(c: &[u8; 128]) -> f32 {
    c.iter().map(|&v| v as f32).sum::<f32>() / 128.
}
fn sample(audio: &Audio, t: f64, hz: f64) -> f32 {
    let pos = (t - audio.start) * hz;
    let at = |i| {
        if hz == 100. {
            audio.col(i).map(envelope).unwrap_or_default()
        } else {
            audio.pcm(i).unwrap_or_default() as f32
        }
    };
    if pos < 0. {
        return 0.;
    }
    let i = pos as usize;
    let f = pos.fract() as f32;
    at(i) * (1. - f) + at(i + 1) * f
}
fn prefix(x: &[f32]) -> Vec<(f64, f64)> {
    let mut acc = (0., 0.);
    let mut out = vec![acc];
    for &v in x {
        let v = v as f64;
        acc.0 += v;
        acc.1 += v * v;
        out.push(acc)
    }
    out
}
// Correlación de Pearson en el solapamiento real de cada desplazamiento.
fn correlate(a: &[f32], b: &[f32], pad: usize, valid: std::ops::Range<usize>) -> Vec<f64> {
    let n = (a.len() + b.len()).next_power_of_two();
    let plan = Plan::new(n);
    let transform = |v: &[f32]| {
        let mut buf = vec![Complex32::default(); n];
        for (z, x) in buf.iter_mut().zip(v) {
            z.re = *x
        }
        plan.run(&mut buf, false);
        buf
    };
    let mut ab = transform(a);
    let fb = transform(b);
    for (x, y) in ab.iter_mut().zip(fb) {
        *x = x.conj() * y
    }
    plan.run(&mut ab, true);
    let pa = prefix(a);
    let pb = prefix(b);
    (0..=2 * pad)
        .map(|k| {
            let l = valid.start.saturating_sub(k);
            let h = a.len().min(valid.end.saturating_sub(k));
            if h <= l + a.len() / 3 {
                return 0.;
            }
            let m = (h - l) as f64;
            let stats = |p: &[(f64, f64)], i: usize| {
                let s = p[h + i].0 - p[l + i].0;
                (s, p[h + i].1 - p[l + i].1 - s * s / m)
            };
            let (sa, va) = stats(&pa, 0);
            let (sb, vb) = stats(&pb, k);
            if va < 1e-5 || vb < 1e-5 {
                return 0.;
            }
            ((ab[k].re as f64 / n as f64 - sa * sb / m) / (va * vb).sqrt()).clamp(-1., 1.)
        })
        .collect()
}
struct Search<'a> {
    a: &'a Audio,
    b: &'a Audio,
    center: f64,
}
impl Search<'_> {
    fn scan(&self, hz: f64, window: f64, range: f64, offset: f64, r: f64) -> (f64, f64, f64) {
        let lo = (self.center - window / 2.).max(self.a.start);
        let hi = (self.center + window / 2.).min(self.a.end());
        let len = ((hi - lo) * hz) as usize;
        let pad = (range * hz).ceil() as usize;
        let time =
            |i: usize| self.center - offset + (lo - self.center + (i as f64 - pad as f64) / hz) / r;
        let mut a: Vec<_> = (0..len)
            .map(|i| sample(self.a, lo + i as f64 / hz, hz))
            .collect();
        let mut b: Vec<_> = (0..len + 2 * pad)
            .map(|i| sample(self.b, time(i), hz))
            .collect();
        let edge = |t: f64| ((t - time(0)) * hz * r).ceil().clamp(0., b.len() as f64) as usize;
        let valid = edge(self.b.start)..edge(self.b.end());
        if valid.is_empty() {
            return (0., 0., 0.);
        }
        let center = |v: &mut [f32]| {
            let mean = v.iter().map(|&x| x as f64).sum::<f64>() / v.len() as f64;
            for x in v {
                *x -= mean as f32
            }
        };
        center(&mut a);
        center(&mut b[valid.clone()]);
        let c = correlate(&a, &b, pad, valid);
        let (i, &peak) = c
            .iter()
            .enumerate()
            .max_by(|x, y| x.1.total_cmp(y.1))
            .unwrap();
        let second = c
            .iter()
            .enumerate()
            .filter(|(j, _)| i.abs_diff(*j) > if hz == 100. { 25 } else { 16 })
            .map(|(_, v)| *v)
            .fold(0., f64::max);
        let mut lag = i as f64 - pad as f64;
        if i > 0 && i + 1 < c.len() {
            let (l, h) = (c[i - 1], c[i + 1]);
            lag += 0.5 * (h - l) / (2. * peak - l - h).max(1e-10);
        }
        (offset - lag / hz / r, peak, peak / second.max(1e-6))
    }
    // Mismo idioma: envolvente en todo el rango y luego PCM a ±20 ms.
    fn same(&self, window: f64, range: f64, offset: f64) -> Result<(f64, f64)> {
        let mut best = (0., 0., 1.);
        for r in SPEEDS {
            let (d, peak, _) = self.scan(100., window, range, offset, r);
            if peak > best.1 {
                best = (d, peak, r)
            }
        }
        ensure!(
            best.1 > 0.,
            say!(
                "No hay señal común suficiente",
                "Not enough signal in common"
            )
        );
        let (d, peak, ratio) = self.scan(HZ, window.min(20.), 0.020, best.0, best.2);
        ensure!(
            peak > 0.,
            say!("Sin correlación en el audio", "No correlation in the audio")
        );
        Ok((1000. * d, peak * (1. - 0.5 / ratio.max(1.))))
    }
    // Doblajes: PCM aplanado en todo el rango. None = sin señal o sin solape suficiente.
    fn dubbed(&self, window: f64, range: f64, offset: f64) -> Option<(f64, f64)> {
        let half = window.min(120.) / 2.;
        let lo = (self.center - half).max(self.a.start);
        let hi = (self.center + half).min(self.a.end());
        let len = ((hi - lo) * HZ) as usize;
        let pad = (range * HZ).ceil() as usize;
        // Los desfases de más solo sirven para medir el ruido.
        let wide = pad.max(NOISE);
        let lags = 2 * wide + 1;
        // Lo que `needed` no garantiza es ausente: no debe influir qué bloques estén cargados.
        let (from, to) = needed(self.center, window, range, offset)[1];
        let (from, to) = (self.b.start.max(from + 0.001), self.b.end().min(to - 0.001));
        let n = (len + lags)
            .min((len * 3 / 2).max(1 << 20))
            .next_power_of_two();
        let step = n - len;
        let plan = Plan::new(n);
        let a: Vec<_> = (0..len)
            .map(|i| sample(self.a, lo + i as f64 / HZ, HZ))
            .collect();
        let a = whiten(&a, &plan, n);
        let ea = energy(&a);
        if ea[len] < 1e-3 {
            return None;
        }
        let mut fa = complex(&a, 0, n);
        plan.run(&mut fa, false);
        // Solapar-guardar: cada tramo resuelve `step` desfases.
        let part = |r: f64, first: usize| {
            let count = step.min(lags - first);
            let time = |i: usize| {
                let i = (first + i) as f64 - wide as f64;
                self.center - offset + (lo - self.center + i / HZ) / r
            };
            let edge = |t: f64| {
                ((t - time(0)) * HZ * r)
                    .ceil()
                    .clamp(0., (len + count) as f64) as usize
            };
            let valid = edge(from)..edge(to);
            if valid.len() <= len / 3 {
                return vec![f32::NAN; count];
            }
            let b: Vec<_> = valid.clone().map(|i| sample(self.b, time(i), HZ)).collect();
            let b = whiten(&b, &plan, n);
            let mut x = complex(&b, valid.start, n);
            plan.run(&mut x, false);
            for (x, a) in x.iter_mut().zip(&fa) {
                *x *= a.conj()
            }
            plan.run(&mut x, true);
            let eb = energy(&b);
            (0..count)
                .map(|k| {
                    let l = valid.start.saturating_sub(k);
                    let h = len.min(valid.end.saturating_sub(k));
                    if h <= l + len / 3 {
                        return f32::NAN;
                    }
                    let e = (ea[h] - ea[l]) * (eb[h + k - valid.start] - eb[l + k - valid.start]);
                    if e < 1e-6 {
                        return f32::NAN;
                    }
                    (x[k].re as f64 / n as f64 / e.sqrt()).clamp(-1., 1.) as f32
                })
                .collect()
        };
        let search = |speeds: &[f64]| {
            let jobs: Vec<_> = speeds
                .iter()
                .flat_map(|&r| (0..lags).step_by(step).map(move |k| (r, k)))
                .collect();
            let parts: Vec<Vec<f32>> = jobs.par_iter().map(|&(r, k)| part(r, k)).collect();
            speeds
                .iter()
                .zip(parts.chunks(lags.div_ceil(step)))
                .filter_map(|(r, parts)| {
                    let (lag, z, ratio) = summit(&parts.concat(), wide - pad..wide + pad + 1)?;
                    Some((offset - (lag - wide as f64) / HZ / r, z, ratio))
                })
                // A igual confianza (casi siempre 0) decide la altura.
                .max_by(|x, y| {
                    let key = |m: &(f64, f64, f64)| (trust(m.1, m.2), m.1);
                    key(x).partial_cmp(&key(y)).unwrap()
                })
        };
        // Lo normal es la misma velocidad: si ya destaca, sobran las otras seis.
        let best = search(&SPEEDS[..1])
            .filter(|m| m.1 >= CLEAR && m.2 >= RATIO.end)
            .or_else(|| search(&SPEEDS));
        best.map(|(d, z, ratio)| (1000. * d, trust(z, ratio)))
    }
}
// Pico dentro de `range`: posición, altura frente al ruido y ventaja sobre el rival.
// NaN marca los desfases sin solape suficiente.
fn summit(c: &[f32], range: Range<usize>) -> Option<(f64, f64, f64)> {
    let valid = |range: Range<usize>| range.filter(|&i| !c[i].is_nan());
    let searched = valid(range.clone()).count();
    let i = valid(range.clone()).max_by(|&i, &j| c[i].total_cmp(&c[j]))?;
    let peak = c[i] as f64;
    let (mut n, mut sum, mut squares) = (0., 0., 0.);
    for j in valid(0..c.len()).filter(|j| i.abs_diff(*j) > 40) {
        let v = c[j] as f64;
        n += 1.;
        sum += v;
        squares += v * v;
    }
    let sd = (squares / n - (sum / n).powi(2)).sqrt();
    // Con NaN (sin desfases para el ruido) tampoco hay medida.
    if !(peak > 0. && sd > 1e-9) {
        return None;
    }
    let rival = valid(range.clone())
        .filter(|j| i.abs_diff(*j) > 400)
        .map(|j| c[j] as f64)
        .fold(0., f64::max);
    let mut lag = i as f64;
    if i > range.start && i + 1 < range.end {
        let (l, h) = (c[i - 1] as f64, c[i + 1] as f64);
        if !(l + h).is_nan() {
            lag += 0.5 * (h - l) / (2. * peak - l - h).max(1e-10);
        }
    }
    let chance = (2. * ((searched * SPEEDS.len()) as f64).ln()).sqrt();
    Some((lag, peak / sd / chance, peak / rival.max(1e-6)))
}
// Medido con películas reales, ventana de 60 s y ±10 s. 310 puntos de películas distintas:
// altura ≤ 1,18 y ventaja ≤ 1,38. 296 aciertos entre doblajes: altura ≥ 1,22, casi siempre > 2,6.
const Z_FLOOR: f64 = 1.25;
const Z_SCALE: f64 = 2.2;
/// Ventaja sobre el rival desde la que se empieza a confiar y con la que ya no resta.
const RATIO: Range<f64> = 1.2..1.8;
/// Dos doblajes pueden mezclar la música unos ms corrida: nunca es del todo seguro.
const TOP: f64 = 0.95;
fn trust(z: f64, ratio: f64) -> f64 {
    let height = 1. - (-(z - Z_FLOOR).max(0.) / Z_SCALE).exp();
    TOP * height * ((ratio - RATIO.start) / (RATIO.end - RATIO.start)).clamp(0., 1.)
}
fn complex(x: &[f32], at: usize, n: usize) -> Vec<Complex32> {
    let mut out = vec![Complex32::default(); n];
    for (z, x) in out[at..].iter_mut().zip(x) {
        z.re = *x
    }
    out
}
// Energía acumulada.
fn energy(x: &[f32]) -> Vec<f64> {
    let mut sum = 0.;
    std::iter::once(0.)
        .chain(x.iter().map(|&v| {
            sum += v as f64 * v as f64;
            sum
        }))
        .collect()
}
/// Iguala el espectro y luego el nivel en el tiempo: así la voz, distinta en cada doblaje,
/// deja de tapar la música y los efectos comunes.
pub fn flatten(x: &[f32]) -> Vec<f32> {
    let n = x.len().next_power_of_two().max(2);
    whiten(x, &Plan::new(n), n)
}
// `n` = tamaño de `plan`.
fn whiten(x: &[f32], plan: &Plan, n: usize) -> Vec<f32> {
    // Un valor constante también es silencio: solo daría los bordes del tramo.
    if x.iter().all(|v| *v == x[0]) {
        return vec![0.; x.len()];
    }
    let mut f = complex(x, 0, n);
    plan.run(&mut f, false);
    let bin = |hz: f64| (hz * n as f64 / HZ).round() as usize;
    let mut sum = 0.;
    let sums: Vec<f64> = std::iter::once(0.)
        .chain(f[..=n / 2].iter().map(|v| {
            sum += v.norm_sqr() as f64;
            sum
        }))
        .collect();
    let smooth = |k: usize| {
        let (l, h) = (k.saturating_sub(bin(5.)), (k + bin(5.)).min(n / 2) + 1);
        (sums[h] - sums[l]).max(0.) / (h - l) as f64
    };
    let floor = (0..=n / 2).map(smooth).fold(0., f64::max) * 1e-7 + 1e-9;
    let band = bin(60.)..=bin(3700.);
    for k in 0..=n / 2 {
        let gain = if band.contains(&k) {
            (1. / (smooth(k) + floor).sqrt()) as f32
        } else {
            0.
        };
        f[k] *= gain;
        if k > 0 && k < n / 2 {
            f[n - k] *= gain
        }
    }
    drop(sums);
    plan.run(&mut f, true);
    let mut out: Vec<f32> = f[..x.len()].iter().map(|v| v.re).collect();
    drop(f);
    let sums = energy(&out);
    let level = |i: usize| {
        let (l, h) = (i.saturating_sub(400), (i + 401).min(x.len()));
        ((sums[h] - sums[l]).max(0.) / (h - l) as f64).sqrt()
    };
    let mean = (0..x.len()).map(level).sum::<f64>() / x.len() as f64;
    for (i, v) in out.iter_mut().enumerate() {
        *v = (*v as f64 / (level(i) + 0.1 * mean + 1e-9)) as f32
    }
    out
}
// Cubrir todas las relaciones PAL, la interpolación y los 20 ms finos.
pub fn needed(center: f64, window: f64, range: f64, offset: f64) -> [(f64, f64); 2] {
    let half = window / 2.;
    let b = (half + range + 0.04) * 25025. / 24000.;
    [
        (center - half, center + half + 0.01),
        (center - offset - b, center - offset + b),
    ]
}
/// Un cero medido trae ruido de microsegundos: sin esto se lee «-0.00 ms, adelantar B».
pub fn clean(d: f64) -> f64 {
    if d.abs() < 0.005 { 0. } else { d }
}
pub fn auto_align(
    a: &Audio,
    b: &Audio,
    center: f64,
    window: f64,
    range: f64,
    offset: f64,
) -> Result<(f64, f64)> {
    ensure!(
        center >= a.start
            && center < a.end()
            && (0.1..=3600.).contains(&window)
            && (0.001..=300.).contains(&range),
        say!(
            "Centro, ventana o rango fuera de límites",
            "Center, window or range out of bounds"
        )
    );
    for (audio, bounds) in [a, b]
        .into_iter()
        .zip(needed(center, window, range, offset))
    {
        if let Some(i) = audio.missing(bounds) {
            anyhow::bail!(say!(
                "Falta analizar audio en {:.3} s",
                "Audio not analyzed yet at {:.3} s",
                audio.start + i as f64 * 10.
            ));
        }
    }
    let s = Search { a, b, center };
    let old = s.same(window, range, offset);
    if old.as_ref().is_ok_and(|m| m.1 >= SURE) {
        return old;
    }
    match (old, s.dubbed(window, range, offset)) {
        (Err(e), None) => Err(e),
        (Err(_), Some(new)) => Ok(new),
        // Aunque no coincidan: los errores del nuevo no pasan de 0,07; los del viejo llegan a 0,19.
        (Ok(old), Some(new)) if new.1 >= old.1 => Ok(new),
        (Ok(old), Some(new)) if (new.0 - old.0).abs() < 5. => Ok(old),
        (Ok((d, c)), _) => Ok((d, c.min(DOUBT))),
    }
}
#[cfg(test)]
pub mod tests {
    use super::*;
    fn random(mut seed: u32) -> impl FnMut() -> f64 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f64 / u32::MAX as f64 * 2. - 1.
        }
    }
    // Ruido por encima (`high`) o por debajo del corte `k`, con golpes de `length` segundos
    // que se apagan y pausas al azar. Potencia media 1.
    fn bursts(seconds: f64, seed: u32, k: f64, high: bool, length: f64) -> Vec<f64> {
        let mut next = random(seed);
        let (mut low, mut lower, mut level, mut wait) = (0., 0., 0., 0.);
        let mut x: Vec<f64> = (0..(seconds * HZ) as usize)
            .map(|_| {
                if wait <= 0. {
                    level = next().abs();
                    wait = length * (0.5 + next().abs()) * HZ;
                }
                wait -= 1.;
                level *= 1. - 2. / (length * HZ);
                let v = next();
                low += (v - low) * k;
                lower += (low - lower) * k;
                level * if high { v - low } else { lower }
            })
            .collect();
        let rms = (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt();
        x.iter_mut().for_each(|v| *v /= rms);
        x
    }
    pub fn effects(seconds: f64, seed: u32) -> Vec<f64> {
        bursts(seconds, seed, 0.3, true, 0.7)
    }
    /// Pista doblada: efectos comunes y encima una voz grave propia, `voice` veces más fuerte.
    pub fn dub(effects: &[f64], seed: u32, voice: f64, gain: f64) -> Audio {
        let own = bursts(effects.len() as f64 / HZ + 1., seed, 0.15, false, 0.2);
        let pcm = effects
            .iter()
            .zip(own)
            .map(|(e, v)| (gain * (e + voice * v)) as i16)
            .collect();
        Audio::new(0., pcm, &Default::default()).unwrap()
    }
    /// Voz frente a efectos: en el mono de un 5.1 manda el canal central.
    const SURROUND: f64 = 8.;
    const STEREO: f64 = 4.;
    #[test]
    fn dubs() {
        let fx = effects(22., 1);
        for (voice, seed) in [(SURROUND, 20), (STEREO, 30)] {
            let a = dub(&fx, seed, voice, 500.);
            let b = dub(&fx[10800..], seed + 1, voice, 300.);
            for (a, b, d) in [(&a, &b, 1350.), (&b, &a, -1350.)] {
                let s = Search { a, b, center: 10. };
                let old = s.same(12., 3., 0.);
                let new = auto_align(a, b, 10., 12., 3., 0.).unwrap();
                println!("{old:?} {new:?}");
                assert!(old.is_err() || old.is_ok_and(|m| m.1 < 0.12));
                assert!((new.0 - d).abs() < 1. && new.1 >= 0.12, "{new:?}");
            }
        }
    }
    #[test]
    fn unrelated() {
        for (seed, voice) in [(1, SURROUND), (5, STEREO)] {
            let a = dub(&effects(22., seed), seed + 1, voice, 500.);
            let b = dub(&effects(22., seed + 2), seed + 3, voice, 300.);
            let m = auto_align(&a, &b, 10., 12., 3., 0.);
            println!("{m:?}");
            assert!(m.is_err() || m.is_ok_and(|m| m.1 < 0.05));
        }
    }
    #[test]
    fn same_track_keeps_the_old_result() {
        let a = dub(&effects(22., 1), 2, STEREO, 500.);
        let late = (4000..a.len).filter_map(|i| a.pcm(i)).collect();
        let b = Audio::new(0., late, &Default::default()).unwrap();
        for b in [&a, &b] {
            let s = Search {
                a: &a,
                b,
                center: 10.,
            };
            let old = s.same(12., 3., 0.).unwrap();
            println!("{old:?}");
            assert!(old.1 >= SURE);
            assert_eq!(auto_align(&a, b, 10., 12., 3., 0.).unwrap(), old);
        }
    }
    #[test]
    fn pal_dubs() {
        let r = 25025. / 24000.;
        let fx = effects(24., 1);
        let fast: Vec<_> = (0..(fx.len() as f64 / r) as usize - 1)
            .map(|i| {
                let p = i as f64 * r;
                let (i, f) = (p as usize, p.fract());
                fx[i] * (1. - f) + fx[i + 1] * f
            })
            .collect();
        let a = dub(&fx, 2, STEREO, 500.);
        let b = dub(&fast, 3, STEREO, 300.);
        let m = auto_align(&a, &b, 11., 14., 2., 0.).unwrap();
        println!("{m:?}");
        assert!((m.0 - 11000. * (1. - 1. / r)).abs() < 2. && m.1 >= 0.12);
    }
    #[test]
    fn short_range_and_silence() {
        let fx = effects(22., 1);
        let a = dub(&fx, 2, SURROUND, 500.);
        let b = dub(&fx[4000..], 3, SURROUND, 300.);
        let m = auto_align(&a, &b, 10., 12., 1., 0.).unwrap();
        assert!((m.0 - 500.).abs() < 1. && m.1 >= 0.12, "{m:?}");
        let m = auto_align(&a, &b, 10., 12., 0.001, 0.5).unwrap();
        assert!((m.0 - 500.).abs() < 1. && m.1.is_finite(), "{m:?}");
        // Ventana mínima y pegada al borde: basta con que no falle feo.
        if let Ok(m) = auto_align(&a, &b, 0., 0.1, 0.001, 0.) {
            assert!(m.0.is_finite() && m.1.is_finite(), "{m:?}");
        }
        let mute = dub(&vec![0.; fx.len()], 4, 0., 0.);
        for (a, b) in [(&mute, &mute), (&a, &mute), (&mute, &a)] {
            assert!(auto_align(a, b, 10., 12., 1., 0.).is_err());
        }
        assert!(flatten(&[]).is_empty());
        for x in [
            vec![0.; 9000],
            vec![7.; 9000],
            [vec![0.; 9000], vec![9.]].concat(),
        ] {
            assert!(flatten(&x).iter().all(|v| v.is_finite()));
        }
    }
    #[test]
    fn drift() {
        let f = drift_fit(&[(1., 0.), (1002., 1000.)]).unwrap();
        assert!((f.r - 1.001).abs() < 1e-9);
        assert!((f.d_ms + 1.).abs() < 1e-8);
        assert!(f.residual < 1e-7);
        assert_eq!(f.fraction(), (1001, 1000));
    }
    #[test]
    fn signs() {
        let mut seed = 42u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as i16 as i32
        };
        let x: Vec<_> = (0..96000)
            .map(|i| (noise() / (2 + (i / 2700 * 7) % 11)) as i16)
            .collect();
        let y = x[3200..]
            .windows(2)
            .map(|w| ((w[0] as i32 * 3 + w[1] as i32) / 4 + noise() / 30) as i16)
            .collect();
        let a = Audio::new(0., x, &Default::default()).unwrap();
        let b = Audio::new(0., y, &Default::default()).unwrap();
        for (u, v, d) in [(&a, &b, 400.), (&b, &a, -400.)] {
            assert!((auto_align(u, v, 6., 10., 2., 0.).unwrap().0 - d).abs() < 1.);
        }
    }
}
