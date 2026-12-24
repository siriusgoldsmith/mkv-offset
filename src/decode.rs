use crate::{
    lang::say,
    lean::{Feed, Tune},
    probe::{Track, command},
    spectrogram,
};
use anyhow::{Context, Result, ensure};
use std::{
    io::{BufReader, Read},
    ops::Range,
    path::Path,
    process::Stdio,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub percent: AtomicUsize,
    /// Tramos resueltos por la vía rápida: las pruebas distinguen así la vuelta atrás.
    pub lean: AtomicUsize,
    child: Mutex<Option<std::process::Child>>,
}

impl Progress {
    pub fn stop(&self) {
        self.cancel.store(true, Relaxed);
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }
}
pub const BLOCK: usize = 80000;
pub struct Block {
    pub pcm: Box<[i16]>,
    pub spec: Box<[[u8; 128]]>,
}
#[derive(Clone)]
pub struct Audio {
    pub start: f64,
    pub len: usize,
    pub blocks: Vec<Option<Arc<Block>>>,
    full: Option<Arc<Block>>,
}
impl Audio {
    pub fn empty(start: f64, end: f64) -> Self {
        let len = ((end - start) * 8000.).round() as usize;
        Self {
            start,
            len,
            full: None,
            blocks: vec![None; len.div_ceil(BLOCK)],
        }
    }
    pub fn end(&self) -> f64 {
        self.start + self.len as f64 / 8000.
    }
    pub fn indices(&self, (lo, hi): (f64, f64)) -> Range<usize> {
        let at = |v: f64| ((v - self.start) / 10.).clamp(0., self.blocks.len() as f64);
        at(lo).floor() as usize..at(hi).ceil() as usize
    }
    pub fn missing(&self, bounds: (f64, f64)) -> Option<usize> {
        if self.full.is_some() {
            return None;
        }
        self.indices(bounds).find(|&i| self.blocks[i].is_none())
    }
    pub fn pcm(&self, i: usize) -> Option<i16> {
        if let Some(b) = &self.full {
            return b.pcm.get(i).copied();
        }
        self.blocks
            .get(i / BLOCK)?
            .as_ref()?
            .pcm
            .get(i % BLOCK)
            .copied()
    }
    pub fn col(&self, i: usize) -> Option<&[u8; 128]> {
        if let Some(b) = &self.full {
            return b.spec.get(i);
        }
        self.blocks.get(i / 1000)?.as_ref()?.spec.get(i % 1000)
    }
    pub fn new(start: f64, pcm: Vec<i16>, p: &Progress) -> Result<Self> {
        ensure!(!pcm.is_empty(), say!("Audio vacío", "Empty audio"));
        let spec = spectrogram::compute(&pcm, p)?;
        let mut a = Self::empty(start, start + pcm.len() as f64 / 8000.);
        a.full = Some(Arc::new(Block {
            pcm: pcm.into_boxed_slice(),
            spec: spec.into_boxed_slice(),
        }));
        Ok(a)
    }
    pub fn fill(&mut self, path: &Path, t: &Track, ids: Range<usize>, p: &Progress) -> Result<()> {
        // 560 = primer múltiplo del salto de 80 que cubre la media FFT.
        let first = ids.start * BLOCK;
        let lo = first.saturating_sub(560);
        let hi = (ids.end * BLOCK + 560).min(self.len);
        let pcm = load_range(
            path,
            t,
            self.start + lo as f64 / 8000.,
            self.start + hi as f64 / 8000.,
            p,
        )?;
        ensure!(
            pcm.len() >= hi - lo || (hi == self.len && hi - lo - pcm.len() <= 800),
            say!(
                "Audio incompleto cerca de {:.3} s",
                "Incomplete audio near {:.3} s",
                self.start + lo as f64 / 8000.
            )
        );
        let spec = spectrogram::compute(&pcm, p)?;
        for i in ids {
            let l = i * BLOCK - lo;
            let h = (l + BLOCK).min(pcm.len());
            ensure!(
                h >= l || i * BLOCK + BLOCK >= self.len,
                say!(
                    "Tramo incompleto en {} s",
                    "Incomplete section at {} s",
                    i * 10
                )
            );
            let l = l.min(h);
            self.blocks[i] = Some(Arc::new(Block {
                pcm: pcm[l..h].into(),
                spec: spec[l / 80..h.div_ceil(80)].into(),
            }));
        }
        Ok(())
    }
}
pub fn load_range(path: &Path, t: &Track, t0: f64, t1: f64, p: &Progress) -> Result<Vec<i16>> {
    let sample = |v: f64| ((v - t.start) * 8000.).round() as usize;
    let (l, h) = (sample(t0), sample(t1));
    ensure!(h > l, say!("Intervalo vacío", "Empty interval"));
    decode(path, t, l, h, "", p)
}
/// Primero la vía rápida. Si algo no cuadra, el mismo tramo con ffmpeg sobre el archivo.
fn decode(
    path: &Path,
    t: &Track,
    l: usize,
    h: usize,
    extra: &str,
    p: &Progress,
) -> Result<Vec<i16>> {
    if let Ok(pcm) = fast(path, t, l, h, extra, p, &Tune::default()) {
        p.lean.fetch_add(1, Relaxed);
        return Ok(pcm);
    }
    ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
    let cmd = aligned(Some(path), t, l, 8000, Some(h), extra);
    Ok(run(cmd, t.index, (h - l) as f64 / 8000., p, None)?.0)
}
pub fn fast(
    path: &Path,
    t: &Track,
    l: usize,
    h: usize,
    extra: &str,
    p: &Progress,
    tune: &Tune,
) -> Result<Vec<i16>> {
    // Un segundo de más: el remuestreador y el decodificador necesitan algo tras el corte.
    let until = t.start + h as f64 / 8000. + 1.;
    let feed = Feed::open(path, t, seek(t, l, 8000).1, until, tune)?;
    let cmd = aligned(None, t, l, 8000, Some(h), extra);
    let (pcm, eof) = run(cmd, 0, (h - l) as f64 / 8000., p, Some(feed))?;
    // Al final de la pista pueden faltar hasta 0,1 s, igual que tolera Audio::fill.
    ensure!(
        pcm.len() >= h - l || (eof && !pcm.is_empty() && h - l - pcm.len() <= 800),
        say!(
            "Menos muestras de las pedidas",
            "Fewer samples than requested"
        )
    );
    Ok(pcm)
}
/// Segundo entero de la pista donde se alinea el remuestreador, e instante de búsqueda
/// (None: desde el principio del archivo).
pub fn seek(t: &Track, l: usize, rate: usize) -> (usize, Option<f64>) {
    let anchor = (l / rate).saturating_sub(1);
    let seek = t.start + anchor as f64 - 1.;
    (anchor, (anchor > 0 && seek > 0.).then_some(seek))
}
/// Sin `path`, ffmpeg lee por la entrada estándar lo que manda `lean`.
/// `extra` se añade al filtro: otro -af descartaría el recorte por muestra.
pub fn aligned(
    path: Option<&Path>,
    t: &Track,
    l: usize,
    rate: usize,
    end: Option<usize>,
    extra: &str,
) -> std::process::Command {
    let (anchor, seek) = seek(t, l, rate);
    let mut cmd = command("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-copyts"]);
    if let (Some(seek), Some(_)) = (seek, path) {
        cmd.args([
            "-seek_timestamp",
            "1",
            "-ss",
            &seek.to_string(),
            "-noaccurate_seek",
        ]);
    }
    // MKV redondea los PTS a ms. Reconstruir el origen una vez y contar
    // muestras nativas, sin acumular el redondeo de paquetes posteriores.
    let pts = format!("(STARTPTS-{}*SR)", t.start);
    let origin = if seek.is_none() {
        "0".into()
    } else {
        match t.codec.as_str() {
            // Una trama dura menos que el ms de los PTS. ffmpeg los suaviza, y queda una
            // fracción de trama fija por archivo: 0–0,2, 0,2–0,4 o 0,4–0,6 en películas
            // reales. Con round, la última caería a un lado u otro según el tramo.
            "truehd" => format!("floor({pts}/NB_SAMPLES+0.3)*NB_SAMPLES"),
            "ac3" | "eac3" | "aac" | "dts" | "flac" => {
                format!("round(({pts}+{0})/NB_SAMPLES)*NB_SAMPLES-{0}", t.padding)
            }
            _ => pts,
        }
    };
    let tail = end
        .map(|h| format!(":end_sample={}", h - anchor * rate))
        .unwrap_or_default();
    let whole = match t.codec.as_str() {
        _ if seek.is_none() => "",
        // El primer cuadro sale en la siguiente sincronización mayor (cada ~0,1 s en disco),
        // pero con el PTS del primer paquete leído. Los siguientes llevan el suyo, y en unos
        // pocos ffmpeg asienta la fracción de trama.
        "truehd" => "aselect='gt(n,23)',",
        // Al abrir un flujo, ffmpeg recorta 256 muestras del primer cuadro (con -ss no).
        // Ese cuadro cojo rompe la rejilla: se cuenta desde el siguiente.
        "ac3" | "eac3" if path.is_none() => "aselect='gt(n,0)',",
        _ => "",
    };
    let filter = format!(
        "{whole}asetpts='if(eq(N,0),st(0,{origin}),ld(0)+N)',atrim=start={anchor},asetpts=N/SR/TB,aresample={rate},atrim=start_sample={}{tail}{extra}",
        l - anchor * rate
    );
    match path {
        Some(path) => cmd.arg("-i").arg(path),
        None => cmd.args(["-f", "matroska", "-i", "pipe:0"]),
    };
    cmd.args(["-af", &filter]);
    cmd
}
pub fn load(path: &Path, t: &Track, duration: f64, p: &Progress) -> Result<Audio> {
    let mut cmd = command("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-i"]).arg(path);
    Audio::new(t.start, run(cmd, t.index, duration, p, None)?.0, p)
}
/// Devuelve las muestras y si `feed` llegó al final del archivo.
fn run(
    mut cmd: std::process::Command,
    index: usize,
    duration: f64,
    p: &Progress,
    feed: Option<Feed>,
) -> Result<(Vec<i16>, bool)> {
    ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
    if feed.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd
        .args([
            "-map",
            &format!("0:a:{index}"),
            "-vn",
            "-sn",
            "-dn",
            "-ac",
            "1",
            "-ar",
            "8000",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            say!(
                "No se pudo iniciar ffmpeg. Ponlo junto a mkv-offset.exe o en el PATH",
                "Could not start ffmpeg. Put it next to mkv-offset.exe or in the PATH"
            )
        })?;
    let mut err = child.stderr.take().unwrap();
    let errors = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let stop = Arc::new(AtomicBool::new(false));
    let feeder = feed.zip(child.stdin.take()).map(|(feed, pipe)| {
        let stop = stop.clone();
        std::thread::spawn(move || feed.run(pipe, &stop))
    });
    let mut input = BufReader::new(child.stdout.take().unwrap());
    *p.child.lock().unwrap() = Some(child);
    let mut pcm = Vec::with_capacity((duration * 8000.).clamp(0., 100_000_000.) as usize);
    let mut buf = [0; 65536];
    let result = (|| -> Result<()> {
        loop {
            ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
            let n = input.read(&mut buf[..65535])?;
            if n == 0 {
                break;
            }
            if n % 2 == 1 {
                input.read_exact(&mut buf[n..=n])?
            }
            pcm.extend(
                buf[..n + n % 2]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|x| i16::from_le_bytes([x[0], x[1]])),
            );
            p.percent.store(
                ((pcm.len() as f64 / duration.max(1.) / 160.) as usize).min(49),
                Relaxed,
            );
        }
        Ok(())
    })();
    let mut child = p.child.lock().unwrap().take().unwrap();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let msg = errors.join().unwrap_or_default();
    // Sin ffmpeg no hay a quién alimentar. Esperar al hilo cuesta como mucho una lectura.
    stop.store(true, Relaxed);
    let fed = feeder.map(|h| h.join());
    result?;
    ensure!(status.success(), "ffmpeg: {msg}");
    let eof = match fed {
        Some(fed) => fed
            .ok()
            .with_context(|| say!("Falló el hilo de lectura", "The reading thread failed"))??,
        None => true,
    };
    Ok((pcm, eof))
}

/// Canal central si lo hay (ahí van los diálogos); si no, la mezcla mono.
pub fn voice(path: &Path, t: &Track, l: usize, h: usize, p: &Progress) -> Result<Vec<i16>> {
    // 6.0(front) y otras disposiciones raras no tienen canal central.
    if matches!(t.layout.split('.').next(), Some("3" | "5" | "6" | "7"))
        && let Ok(pcm) = decode(path, t, l, h, ",pan=mono|c0=FC", p)
    {
        return Ok(pcm);
    }
    decode(path, t, l, h, "", p)
}
pub fn extract(mut cmd: std::process::Command, p: &Progress, duration: f64) -> Result<()> {
    use std::io::BufRead;
    ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
    let mut child = cmd.stdout(Stdio::piped()).spawn()?;
    let out = child
        .stdout
        .take()
        .with_context(|| say!("Sin progreso de ffmpeg", "No progress from ffmpeg"))?;
    *p.child.lock().unwrap() = Some(child);
    if p.cancel.load(Relaxed) {
        p.stop()
    }
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        if let Some(us) = line
            .strip_prefix("out_time_us=")
            .and_then(|v| v.parse::<f64>().ok())
        {
            let seconds = us / 1e6;
            let fraction = if duration > 0. {
                seconds / duration
            } else {
                seconds / (seconds + 600.)
            };
            p.percent
                .store((fraction * 90.).clamp(0., 90.) as usize, Relaxed);
        }
    }
    let status = p
        .child
        .lock()
        .unwrap()
        .take()
        .with_context(|| say!("Falta proceso", "Missing process"))?
        .wait()?;
    ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
    ensure!(
        status.success(),
        say!(
            "ffmpeg no pudo extraer la pista",
            "ffmpeg could not extract the track"
        )
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Requiere ffmpeg y testdata"]
    fn exact_ranges() -> Result<()> {
        let mut ok = true;
        for name in [
            "A",
            "B1_plus2500",
            "B2_minus800",
            "B3_start500",
            "B4_pal_drift",
            "C_dts_plus1000",
            "C_truehd_minus250",
        ] {
            let path = std::path::PathBuf::from(format!("testdata/{name}.mkv"));
            let info = crate::probe::probe(&path)?;
            for t in &info.tracks {
                let p = Progress::default();
                let full = load(&path, t, info.duration, &p)?;
                let mut parts = Audio::empty(t.start, t.end.unwrap_or(info.duration));
                for (lo, hi) in [(57., 83.), (full.end() - 28., full.end() - 2.)] {
                    for i in parts.indices((lo, hi)) {
                        let before = p.lean.load(Relaxed);
                        parts.fill(&path, t, i..i + 1, &p)?;
                        ensure!(p.lean.load(Relaxed) == before + 1, "Hubo vuelta atrás");
                    }
                    let at = |v: f64| ((v - t.start) * 8000.).round() as usize;
                    let (l, h) = (at(lo), at(hi));
                    let x: Vec<_> = (l - 100..h + 100)
                        .map(|i| full.pcm(i).unwrap() as i64)
                        .collect();
                    let y: Vec<_> = (l..h).map(|i| parts.pcm(i).unwrap() as i64).collect();
                    let lag = (0..=200)
                        .max_by_key(|&j| x[j..].iter().zip(&y).map(|(a, b)| a * b).sum::<i64>())
                        .unwrap() as i32
                        - 100;
                    let mut energy = 0i64;
                    let mut error = 0i64;
                    for (&a, &b) in x[100..].iter().zip(&y) {
                        energy += a * a;
                        error += (a - b).pow(2);
                    }
                    let rms = (error as f64 / energy as f64).sqrt();
                    let delta = (l.div_ceil(80)..h.div_ceil(80))
                        .map(|i| {
                            full.col(i)
                                .unwrap()
                                .iter()
                                .zip(parts.col(i).unwrap())
                                .map(|(a, b)| a.abs_diff(*b))
                                .max()
                                .unwrap()
                        })
                        .max()
                        .unwrap();
                    println!(
                        "{name}/{} {lo:.3}-{hi:.3} lag={lag} rms={:.7}% spec={delta}",
                        t.index,
                        rms * 100.
                    );
                    ok &= lag == 0 && rms < 0.01 && delta <= 2;
                }
            }
        }
        assert!(ok);
        Ok(())
    }
    #[test]
    fn missing_audio() {
        let a = Audio::empty(0., 100.);
        assert!(
            crate::align::auto_align(&a, &a, 50., 20., 5., 0.)
                .unwrap_err()
                .to_string()
                .contains("Falta analizar")
        );
    }
}
