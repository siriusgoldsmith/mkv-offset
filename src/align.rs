use crate::{decode::Audio, spectrogram::Plan};
use anyhow::{Result, ensure};
use num_complex::Complex32;
use serde::Serialize;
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
        "Centro, ventana o rango fuera de límites"
    );
    for (audio, bounds) in [a, b]
        .into_iter()
        .zip(needed(center, window, range, offset))
    {
        if let Some(i) = audio.missing(bounds) {
            anyhow::bail!(
                "Falta analizar audio en {:.3} s",
                audio.start + i as f64 * 10.
            );
        }
    }
    let s = Search { a, b, center };
    let mut best = (0., 0., 1.);
    for r in [
        1.,
        1.001,
        1. / 1.001,
        25025. / 24000.,
        24000. / 25025.,
        25. / 24.,
        24. / 25.,
    ] {
        let (d, peak, _) = s.scan(100., window, range, offset, r);
        if peak > best.1 {
            best = (d, peak, r)
        }
    }
    ensure!(best.1 > 0., "No hay señal común suficiente");
    let (d, peak, ratio) = s.scan(8000., window.min(20.), 0.020, best.0, best.2);
    ensure!(peak > 0., "Sin correlación en el audio");
    Ok((1000. * d, peak * (1. - 0.5 / ratio.max(1.))))
}
#[cfg(test)]
mod tests {
    use super::*;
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
