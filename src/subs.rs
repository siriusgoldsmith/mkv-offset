//! Subtítulos: lectura de tiempos y texto, y medición del offset.
//! Convención: t_A = r · t_B + d. `offset = t_A − t_B`; positivo = retrasar B.
use crate::{
    decode::Progress,
    lang::say,
    probe::{Sub, Track},
};
use anyhow::Result;
use std::path::Path;

/// Tiempos en segundos, en la escala del contenedor (la misma que usan audio y video).
/// `text` ya viene sin etiquetas; vacío si es imagen o si aún no se ha leído.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}
/// Ordenados por `start`. `charset` solo en archivos externos que no son UTF-8 (p. ej. "CP1252").
#[derive(Clone, Debug, Default)]
pub struct Cues {
    pub list: Vec<Cue>,
    pub image: bool,
    pub charset: Option<&'static str>,
}
impl Cues {
    pub fn end(&self) -> f64 {
        self.list.iter().map(|c| c.end).fold(0., f64::max)
    }
    /// Subtítulos visibles en `t` (puede haber varios superpuestos).
    pub fn at(&self, t: f64) -> impl Iterator<Item = &Cue> {
        self.list.iter().filter(move |c| c.start <= t && t < c.end)
    }
}

use anyhow::ensure;
use std::{fs, sync::atomic::Ordering::Relaxed};
pub(crate) fn clean(s: &str) -> String {
    let mut out = String::new();
    let mut end = None;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(e) = end {
            if c == e {
                end = None
            }
        } else {
            match c {
                '{' => end = Some('}'),
                // «I <3 you» no es una etiqueta.
                '<' if chars.peek().is_some_and(|n| n.is_alphabetic() || *n == '/') => {
                    end = Some('>')
                }
                _ => out.push(c),
            }
        }
    }
    out.trim()
        .replace("\\N", "\n")
        .replace("\\n", "\n")
        .replace("\\h", " ")
}
fn timestamp(s: &str) -> Option<f64> {
    let mut v = 0.;
    for x in s.trim().replace(',', ".").split(':') {
        v = v * 60. + x.parse::<f64>().ok()?
    }
    (0.0..1e7).contains(&v).then_some(v)
}
fn parse(data: &[u8], ass: bool) -> Result<Cues> {
    let (s, charset) = if data.starts_with(&[255, 254]) || data.starts_with(&[254, 255]) {
        let le = data[0] == 255;
        let w: Vec<_> = data[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|x| {
                if le {
                    u16::from_le_bytes([x[0], x[1]])
                } else {
                    u16::from_be_bytes([x[0], x[1]])
                }
            })
            .collect();
        (
            String::from_utf16(&w)?,
            Some(if le { "UTF-16LE" } else { "UTF-16BE" }),
        )
    } else if let Ok(s) = std::str::from_utf8(data) {
        (s.trim_start_matches('\u{feff}').to_owned(), None)
    } else {
        const EXT: &str = "€�‚ƒ„…†‡ˆ‰Š‹Œ�Ž��‘’“”•–—˜™š›œ�žŸ";
        (
            data.iter()
                .map(|&x| {
                    if (128..160).contains(&x) {
                        EXT.chars().nth((x - 128) as usize).unwrap_or('�')
                    } else {
                        x as char
                    }
                })
                .collect(),
            Some("CP1252"),
        )
    };
    let mut list = Vec::new();
    let mut lines = s.lines().peekable();
    while let Some(line) = lines.next() {
        let (a, b, text) = if ass {
            let Some(row) = line.trim().strip_prefix("Dialogue:") else {
                continue;
            };
            let v: Vec<_> = row.splitn(10, ',').collect();
            if v.len() != 10 {
                continue;
            }
            (v[1], v[2], clean(v[9]))
        } else {
            let Some((a, b)) = line.split_once("-->") else {
                continue;
            };
            let mut txt = Vec::new();
            while let Some(&l) = lines.peek() {
                if l.trim().is_empty() || l.contains("-->") {
                    break;
                }
                txt.push(l);
                lines.next();
            }
            (
                a,
                b.split_whitespace().next().unwrap_or(""),
                clean(&txt.join("\n")),
            )
        };
        if let (Some(start), Some(end)) = (timestamp(a), timestamp(b))
            && end > start
        {
            list.push(Cue { start, end, text })
        }
    }
    ensure!(
        !list.is_empty(),
        say!("No se encontraron tiempos válidos", "No valid times found")
    );
    list.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(Cues {
        list,
        image: false,
        charset,
    })
}
struct Temp(std::path::PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn fallback(path: &Path, sub: &Sub, p: &Progress, on: &mut dyn FnMut(Cues)) -> Result<()> {
    static ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = loop {
        let file = std::env::temp_dir().join(format!(
            "mkv-offset-{}-{}.mks",
            std::process::id(),
            ID.fetch_add(1, Relaxed)
        ));
        match fs::File::create_new(&file) {
            Ok(_) => break Temp(file),
            // Windows reutiliza los números de proceso: puede ser un resto de otra vez.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    };
    let mut cmd = crate::probe::command("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-y", "-copyts", "-i"])
        .arg(path)
        .args([
            "-map",
            &format!("0:{}", sub.tid),
            "-c",
            "copy",
            "-avoid_negative_ts",
            "disabled",
            "-f",
            "matroska",
            "-progress",
            "pipe:1",
        ])
        .arg(&tmp.0);
    let duration = crate::probe::probe(path).map_or(0., |info| info.duration);
    crate::decode::extract(cmd, p, duration)?;
    crate::mkv::read(&tmp.0, 0, p, on)
}
/// Llama a `on` en cuanto hay tiempos (quizá sin texto) y otra vez cuando está el texto.
pub fn load(path: &Path, sub: &Sub, p: &Progress, on: &mut dyn FnMut(Cues)) -> Result<()> {
    ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    match ext.as_str() {
        "srt" | "ass" | "ssa" | "vtt" => {
            ensure!(
                fs::metadata(path)?.len() <= 64 << 20,
                say!("Archivo de texto demasiado grande", "Text file too large")
            );
            on(parse(
                &fs::read(path)?,
                matches!(ext.as_str(), "ass" | "ssa"),
            )?);
        }
        _ => {
            let idx = path.with_extension("idx");
            let path = if ext == "sub" && idx.exists() {
                &idx
            } else {
                path
            };
            if crate::mkv::read(path, sub.tid, p, on).is_err() {
                ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
                fallback(path, sub, p, on)?;
            }
        }
    }
    p.percent.store(100, Relaxed);
    Ok(())
}
#[derive(Clone, Debug)]
pub struct Segment {
    pub from: f64,
    pub to: f64,
    pub offset_ms: f64,
    pub confidence: f64,
}
/// `segments` en tiempo de A. Más de uno = las versiones tienen cortes distintos.
#[derive(Clone, Debug)]
pub struct Measure {
    pub r: f64,
    pub d_ms: f64,
    pub confidence: f64,
    pub segments: Vec<Segment>,
}
impl Measure {
    /// Offset (ms) que corresponde al instante `t` de A.
    pub fn offset_at(&self, t: f64) -> f64 {
        if self.segments.len() > 1 {
            let near = |s: &&Segment| (s.from - t).max(t - s.to).max(0.);
            return self
                .segments
                .iter()
                .min_by(|a, b| near(a).total_cmp(&near(b)))
                .unwrap()
                .offset_ms;
        }
        t * 1000. - (t * 1000. - self.d_ms) / self.r
    }
}
use crate::spectrogram::Plan;
use num_complex::Complex32 as C;
use rayon::prelude::*;
const HZ: f64 = 50.;
pub const RATIOS: [(u32, u32); 7] = [
    (1, 1),
    (25025, 24000),
    (24000, 25025),
    (1001, 1000),
    (1000, 1001),
    (25, 24),
    (24, 25),
];
fn mask(c: &Cues, r: f64, start: f64, n: usize) -> Vec<f32> {
    let mut out = vec![0.; n];
    for x in &c.list {
        let idx = |t: f64| (((t * r - start) * HZ).round() as usize).min(n);
        let l = idx(x.start);
        let h = idx(x.end);
        if h > l {
            out[l..h].fill(1.)
        }
    }
    out
}
fn sums(x: &[f32]) -> Vec<(f64, f64)> {
    let mut v = Vec::with_capacity(x.len() + 1);
    v.push((0., 0.));
    for &z in x {
        let (a, b) = v[v.len() - 1];
        let z = z as f64;
        v.push((a + z, b + z * z))
    }
    v
}
fn stats(v: &[(f64, f64)], i: usize, n: usize) -> (f64, f64) {
    let s = v[i + n].0 - v[i].0;
    (s, (v[i + n].1 - v[i].1 - s * s / n as f64).max(0.))
}
fn peak(a: &[f32], b: &Cues, start: f64, range: f64, offset: f64, r: f64) -> (f64, f64) {
    let k = (range * HZ).round() as usize;
    let origin = start - offset - k as f64 / HZ;
    let y = mask(b, r, origin, a.len() + 2 * k);
    let n = y.len().next_power_of_two();
    let plan = Plan::new(n);
    let fft = |x: &[f32]| {
        let mut z = vec![C::default(); n];
        for (v, &w) in z.iter_mut().zip(x) {
            v.re = w
        }
        plan.run(&mut z, false);
        z
    };
    // La señal de B incluye los dos márgenes, así que estos desfases no dan vuelta en la FFT.
    let mut corr = fft(&y);
    for (c, x) in corr.iter_mut().zip(fft(a)) {
        *c *= x.conj()
    }
    plan.run(&mut corr, true);
    let sa = sums(a);
    let sb = sums(&y);
    let mut best = (0., offset);
    let end = b.end() * r;
    for (i, z) in corr.iter().enumerate().take(2 * k + 1) {
        let d = offset + (k as f64 - i as f64) / HZ;
        let lo = ((d - start) * HZ).round() as usize;
        let hi = (((end + d - start) * HZ).round() as usize).min(a.len());
        let m = hi.saturating_sub(lo);
        if m < a.len() / 2 || m < 10 {
            continue;
        }
        let (x, v) = stats(&sa, lo, m);
        let (y, w) = stats(&sb, i + lo, m);
        if v * w < 1e-6 {
            continue;
        }
        let score = (z.re as f64 / n as f64 - x * y / m as f64) / (v * w).sqrt();
        if score > best.0 {
            best = (score, d)
        }
    }
    best
}
fn solve(a: &[f32], b: &Cues, start: f64, range: f64, offset: f64, voice: bool) -> Result<Measure> {
    ensure!(
        a.len() >= 10
            && a.len() <= 4_000_000
            && (0.0..=3600.).contains(&range)
            && offset.is_finite()
            && !b.list.is_empty(),
        say!("Tramo inválido o vacío", "Invalid or empty section")
    );
    let candidates: Vec<_> = RATIOS
        .par_iter()
        .map(|&(u, v)| {
            let r = u as f64 / v as f64;
            let (s, d) = peak(a, b, start, range, offset, r);
            (s, r, d)
        })
        .collect();
    let mut best = candidates[0];
    for &(s, r, d) in &candidates[1..] {
        if voice && ((r - 1.).abs() * a.len() as f64 / HZ < 0.15 || s < 0.1) {
            continue;
        }
        if s > best.0
            + if best.1 == 1. {
                if voice { 0.025 } else { 0.012 }
            } else {
                0.
            }
        {
            best = (s, r, d)
        }
    }
    let (s, r, d) = best;
    let confidence = if voice {
        (s - 0.07) / 0.28
    } else {
        (s - 0.12) / 0.55
    };
    Ok(Measure {
        r,
        d_ms: (d * 1000.).round(),
        confidence: confidence.clamp(0., 1.),
        segments: vec![],
    })
}
fn refine(a: &Cues, b: &Cues, r: f64, d: f64, from: f64, to: f64) -> f64 {
    let mut errors = Vec::new();
    let mut bins = [0u32; 1201];
    for end in [false, true] {
        let edge = |c: &Cue| if end { c.end } else { c.start };
        let mut y: Vec<_> = b.list.iter().map(|c| edge(c) * r + d).collect();
        y.sort_by(f64::total_cmp);
        for x in a.list.iter().map(edge).filter(|&x| x >= from && x < to) {
            let i = y.partition_point(|&z| z < x);
            for &z in &y[i.saturating_sub(1)..(i + 1).min(y.len())] {
                let e = (x - z) * 1000.;
                if e.abs() <= 600. {
                    errors.push(e);
                    bins[(600. + e).round() as usize] += 1
                }
            }
        }
    }
    let weights: [f64; 181] =
        std::array::from_fn(|i| (-0.5 * ((i as f64 - 90.) / 30.).powi(2)).exp());
    let density = |w: &[u32]| {
        w.iter()
            .zip(&weights)
            .map(|(&n, &k)| n as f64 * k)
            .sum::<f64>()
    };
    let mode = bins
        .windows(181)
        .enumerate()
        .max_by(|(_, x), (_, y)| density(x).total_cmp(&density(y)))
        .map_or(0., |(i, _)| i as f64 - 510.);
    errors.retain(|e| (e - mode).abs() < 80.);
    errors.sort_by(f64::total_cmp);
    d + errors.get(errors.len() / 2).copied().unwrap_or(0.) / 1000.
}
fn cuts(a: &Cues, b: &Cues, signal: &[f32], m: &Measure) -> Vec<Segment> {
    if signal.len() < 37500 || m.confidence < 0.3 || m.r != 1. {
        return vec![];
    }
    let wins: Vec<_> = (0..=signal.len() - 11000)
        .step_by(7500)
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|i| {
            let first = i as f64 / HZ;
            let (s, d) = peak(
                &signal[i..(i + 15000).min(signal.len())],
                b,
                first,
                300.,
                0.,
                1.,
            );
            (first, s, refine(a, b, 1., d, first, first + 300.))
        })
        .collect();
    let mut result: Vec<Segment> = Vec::new();
    for pair in wins.windows(2) {
        let (t, s, d) = pair[0];
        let (_, q, e) = pair[1];
        if s.min(q) < 0.45 || (d - e).abs() > 0.35 {
            continue;
        }
        let shift = (d + e) * 0.5;
        let mut from = 0.;
        if let Some(last) = result.last_mut() {
            let prev = last.offset_ms / 1000.;
            if (shift - prev).abs() < 0.7 {
                continue;
            }
            let matches = |x: f64, delta: f64| {
                let i = b.list.partition_point(|c| c.start + delta < x - 0.18);
                b.list.get(i).is_some_and(|c| c.start + delta <= x + 0.18)
            };
            let mut score = 0;
            // El mejor límite maximiza las coincidencias a ambos lados del corte.
            let mut max_score = 0;
            from = t;
            for c in a
                .list
                .iter()
                .filter(|c| c.start >= t - 300. && c.start < t + 300.)
            {
                let x = c.start;
                score += i32::from(matches(x, prev)) - i32::from(matches(x, shift));
                if score > max_score {
                    max_score = score;
                    from = c.end
                }
            }
            if let Some(first) = a
                .list
                .iter()
                .find(|c| c.start >= from && matches(c.start, shift) && !matches(c.start, prev))
            {
                from = (from + first.start) * 0.5;
            }
            if from <= last.from {
                continue;
            }
            last.to = from;
        }
        result.push(Segment {
            from,
            to: a.end(),
            offset_ms: shift * 1000.,
            confidence: s.min(q).clamp(0., 1.),
        });
    }
    if result.len() < 2 {
        result.clear()
    }
    result
}
/// Subtítulo contra subtítulo, con las pistas completas.
pub fn align(a: &Cues, b: &Cues) -> Result<Measure> {
    ensure!(
        a.end().max(b.end()) < 80000.,
        say!("Pista demasiado larga", "Track too long")
    );
    let x = mask(a, 1., 0., (a.end() * HZ).ceil() as usize);
    let mut m = solve(&x, b, 0., 300., 0., false)?;
    m.d_ms = (refine(a, b, m.r, m.d_ms / 1000., 0., a.end() + 1.) * 1000.).round();
    m.segments = cuts(a, b, &x, &m);
    Ok(m)
}
pub struct Speech {
    pub start: f64,
    pub hz: f64,
    pub level: Vec<f32>,
}

pub fn speech(path: &Path, t: &Track, (lo, hi): (f64, f64), p: &Progress) -> Result<Speech> {
    let start = lo.max(t.start);
    ensure!(
        start.is_finite() && (0.0..=80000.).contains(&(hi - start)) && hi > start,
        say!("Intervalo de audio inválido", "Invalid audio interval")
    );
    let l = ((start - t.start) * 8000.).round() as usize;
    let h = l
        .checked_add(((hi - start) * 8000.).round() as usize)
        .ok_or_else(|| {
            anyhow::anyhow!(say!("Intervalo fuera de escala", "Interval out of range"))
        })?;
    let pcm = crate::decode::voice(path, t, l, h, p)?;
    let plan = Plan::new(256);
    let mut level = Vec::new();
    for (i, frame) in pcm.as_chunks::<160>().0.iter().enumerate() {
        if i % 256 == 0 {
            p.percent.store(50 + i * 50 / (pcm.len() / 160), Relaxed);
        }
        ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
        let mut z = [C::default(); 256];
        for (x, &s) in z.iter_mut().zip(frame) {
            x.re = s as f32
        }
        plan.run(&mut z, false);
        level.push(
            10. * z[8..122]
                .iter()
                .map(|x| x.norm_sqr())
                .sum::<f32>()
                .max(1.)
                .log10(),
        );
    }
    let prefix = sums(&level);
    let n = level.len();
    for (i, x) in level.iter_mut().enumerate() {
        let l = i.saturating_sub(750);
        let h = (i + 750).min(n);
        *x = (*x - ((prefix[h].0 - prefix[l].0) / (h - l) as f64) as f32).clamp(-20., 20.);
    }
    p.percent.store(100, Relaxed);
    Ok(Speech {
        start,
        hz: HZ,
        level,
    })
}
pub fn align_speech(a: &Speech, b: &Cues, range: f64, offset: f64) -> Result<Measure> {
    ensure!(
        a.hz == HZ,
        say!("Frecuencia incompatible", "Incompatible frequency")
    );
    solve(&a.level, b, a.start, range, offset, true)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn externos() {
        let c = parse(b"1:00:00.000 --> 1:00:01,000\r\n<i>\xf1</i>\r\n", false).unwrap();
        assert_eq!(c.charset, Some("CP1252"));
        assert_eq!(c.list[0].text, "ñ");
        assert_eq!(clean(r"{\an8}a\Nb"), "a\nb");
        assert_eq!(clean("<i>I <3</i> you"), "I <3 you");
        let s = "Dialogue: 0,0:00:01.00,0:00:02.00,,,,,,,uno,dos";
        let data: Vec<_> = std::iter::once(0xfeff)
            .chain(s.encode_utf16())
            .flat_map(u16::to_be_bytes)
            .collect();
        assert_eq!(parse(&data, true).unwrap().list[0].text, "uno,dos");
    }
    #[test]
    fn signos() {
        let c = |d: f64| Cues {
            list: [2., 7., 12., 19., 31., 35., 44., 58.]
                .map(|x| Cue {
                    start: x + d,
                    end: x + d + 1.,
                    text: String::new(),
                })
                .to_vec(),
            ..Default::default()
        };
        for d in [-1., 1.] {
            assert_eq!(align(&c(1. + d), &c(1.)).unwrap().d_ms, d * 1000.)
        }
    }

    #[test]
    #[ignore = "Requiere FFmpeg y generate_subs.py"]
    fn copia_conserva_tiempos() -> Result<()> {
        for (file, tid) in [
            ("S_A.mkv", 1),
            ("S_A.mkv", 2),
            ("S_B.mkv", 1),
            ("S_pgs.mkv", 0),
        ] {
            let path = Path::new("testdata").join(file);
            if tid == 0 && !path.exists() {
                continue;
            }
            let p = Progress::default();
            let mut fast = vec![];
            let mut slow = Cues::default();
            crate::mkv::read(&path, tid, &p, &mut |x| fast.push(x))?;
            let sub = Sub {
                tid,
                ..Default::default()
            };
            fallback(&path, &sub, &p, &mut |x| slow = x)?;
            assert_eq!(fast.len(), if slow.image { 1 } else { 2 });
            assert!(fast[0].list.iter().all(|x| x.text.is_empty()));
            let full = fast.last().unwrap();
            assert_eq!(full.list.len(), slow.list.len());
            for (x, y) in full.list.iter().zip(slow.list) {
                assert!(
                    (x.start - y.start).abs() < 0.0011 && (x.end - y.end).abs() < 0.0011,
                    "{file}: {x:?} {y:?}"
                );
                assert_eq!(x.text, y.text);
            }
        }
        Ok(())
    }
}
