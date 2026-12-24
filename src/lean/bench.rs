//! Medición y comparación con el método actual (`leanbench` y pruebas).
use super::*;

/// Muestras con el método actual, bytes que leyó ffmpeg y segundos.
pub fn current(path: &Path, t: &Track, l: usize, h: usize) -> Result<(Vec<i16>, u64, f64)> {
    let start = Instant::now();
    let map = format!("0:a:{}", t.index);
    let out = crate::decode::aligned(Some(path), t, l, 8000, Some(h), "")
        .args(["-v", "verbose", "-map", &map, "-vn", "-sn", "-dn"])
        .args(["-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1"])
        .output()?;
    let secs = start.elapsed().as_secs_f64();
    ensure!(out.status.success(), say!("Falló ffmpeg", "ffmpeg failed"));
    let read = String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|x| x.contains("bytes read"))
        .filter_map(|x| {
            let n = x.split("Statistics: ").nth(1)?.split(' ').next()?;
            n.parse::<u64>().ok()
        })
        .sum();
    let pcm = out.stdout.as_chunks::<2>().0;
    let pcm = pcm.iter().map(|x| i16::from_le_bytes(*x)).collect();
    Ok((pcm, read, secs))
}
/// Desfase con más correlación (±100 muestras) y RMS relativo de la diferencia en 0.
pub fn difference(a: &[i16], b: &[i16]) -> (i64, f64) {
    let n = a.len().min(b.len());
    let sum = |f: &dyn Fn(usize) -> f64| (100..n.saturating_sub(100)).map(f).sum::<f64>();
    let score = |k: i64| sum(&|i| a[i] as f64 * b[(i as i64 + k) as usize] as f64);
    let lag = (-100..=100)
        .map(|k| (k, score(k)))
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .unwrap()
        .0;
    let error = sum(&|i| (a[i] as f64 - b[i] as f64).powi(2));
    let energy = sum(&|i| (a[i] as f64).powi(2));
    let rms = if error == 0. {
        0.
    } else {
        (error / energy).sqrt()
    };
    // Con muestras idénticas (o silencio) el pico no aporta nada.
    (if error == 0. { 0 } else { lag }, rms)
}
/// Segundos hasta tener 250 ms de audio estéreo a 48 kHz, como al empezar a reproducir.
fn startup(path: &Path, t: &Track, at: f64, tune: Option<&Tune>) -> Result<f64> {
    let start = Instant::now();
    let l = ((at - t.start) * 48000.).round() as usize;
    let index = if tune.is_some() { 0 } else { t.index };
    let input = tune.is_none().then_some(path);
    let mut child = crate::decode::aligned(input, t, l, 48000, None, "")
        .args(["-map", &format!("0:a:{index}"), "-vn", "-sn", "-dn"])
        .args(["-ac", "2", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let (pipe, mut out) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let stop = AtomicBool::new(false);
    thread::scope(|s| {
        if let Some(tune) = tune {
            s.spawn(|| -> Result<bool> {
                let seek = crate::decode::seek(t, l, 48000).1;
                Feed::open(path, t, seek, f64::INFINITY, tune)?.run(pipe, &stop)
            });
        }
        let read = out.read_exact(&mut [0; 96000]);
        let secs = start.elapsed().as_secs_f64();
        stop.store(true, Relaxed);
        let _ = child.kill();
        let _ = child.wait();
        read?;
        Ok(secs)
    })
}
/// leanbench archivo pista segundos modos t...
/// Modos separados por comas, uno por instante y en rotación: `actual`, `comparar` o
/// `KB:hilos:ms` (ms > 0 simula esa espera por lectura y 110 MB/s). `a/` delante de
/// `actual` o de `KB:hilos:ms` mide el arranque de la reproducción. `origen`, solo,
/// compara los dos métodos con la decodificación continua desde el principio.
pub fn bench(args: &[String]) -> Result<()> {
    ensure!(
        args.len() >= 5,
        say!(
            "leanbench archivo pista segundos modos t...",
            "leanbench file track seconds modes t..."
        )
    );
    let path = Path::new(&args[0]);
    let info = crate::probe::probe(path)?;
    let t = info
        .tracks
        .get(args[1].parse::<usize>()?)
        .with_context(|| say!("Pista inexistente", "No such track"))?;
    let secs: f64 = args[2].parse()?;
    let modes: Vec<_> = args[3].split(',').collect();
    if modes == ["origen"] {
        // Referencia sin búsqueda: desde el primer cuadro, contando muestras.
        let at: Vec<f64> = args[4..]
            .iter()
            .map(|x| x.parse())
            .collect::<Result<_, _>>()?;
        let n = (secs * 8000.) as usize;
        let end = (at.iter().fold(0f64, |a, &b| a.max(b)) * 8000.) as usize + n + 800;
        let tune = Tune::default();
        let all = crate::decode::fast(path, t, 0, end, "", &Default::default(), &tune)?;
        for at in at {
            let l = (at * 8000.) as usize;
            // Desfase en muestras de 8 kHz donde la diferencia es mínima.
            let best = |x: &[i16]| {
                let power = |x: &[i16]| x.iter().map(|&a| (a as f64).powi(2)).sum::<f64>();
                let (k, d) = (-(l.min(2400) as i64)..=2400)
                    .filter_map(|k| {
                        let y = all.get((l as i64 + k) as usize..)?;
                        let d = x
                            .iter()
                            .zip(y)
                            .map(|(a, b)| (*a as f64 - *b as f64).powi(2));
                        Some((k, d.sum::<f64>()))
                    })
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .unwrap();
                let level = (power(x) / x.len() as f64).sqrt();
                (k, (d / power(x).max(1.)).sqrt(), level)
            };
            let a = current(path, t, l, l + n)?.0;
            let b = crate::decode::fast(path, t, l, l + n, "", &Default::default(), &tune)?;
            println!(
                "{}",
                serde_json::json!({"t":at,"actual":best(&a),"rapida":best(&b)})
            );
        }
        return Ok(());
    }
    // Con menos instantes que modos se repiten: útil para simular sobre un tramo en caché.
    let n = modes.len().max(args.len() - 4);
    for (at, mode) in args[4..].iter().cycle().zip(modes.iter().cycle()).take(n) {
        let l = ((at.parse::<f64>()? - t.start) * 8000.).round() as usize;
        let h = l + (secs * 8000.) as usize;
        let mut line = serde_json::json!({"t":at,"modo":mode});
        let mut tune = Tune::default();
        let play = mode.strip_prefix("a/");
        let mode = &play.unwrap_or(mode);
        if play.is_some() && *mode == "actual" {
            line["ms"] = (startup(path, t, at.parse()?, None)? * 1000.)
                .round()
                .into();
            println!("{line}");
            continue;
        }
        if *mode == "actual" {
            let (_, read, s) = current(path, t, l, h)?;
            line["ms"] = (s * 1000.).round().into();
            line["MB"] = (read as f64 / 1e6).into();
            println!("{line}");
            continue;
        }
        if *mode != "comparar" {
            let v: Vec<f64> = mode.split(':').map(str::parse).collect::<Result<_, _>>()?;
            ensure!(
                v.len() == 3 && v[0] >= 1. && v[1] >= 1. && v[2] >= 0.,
                say!("Modo inválido", "Invalid mode")
            );
            tune.chunk = (v[0] * 1024.) as usize;
            tune.lanes = v[1] as usize;
            tune.stats = Arc::new(Stats {
                net: (v[2] > 0.).then(|| Net {
                    latency: Duration::from_secs_f64(v[2] / 1000.),
                    rate: 110e6,
                    free: Mutex::new(Instant::now()),
                }),
                ..Default::default()
            });
        }
        if play.is_some() {
            line["ms"] = (startup(path, t, at.parse()?, Some(&tune))? * 1000.)
                .round()
                .into();
            println!("{line}");
            continue;
        }
        let start = Instant::now();
        let pcm = crate::decode::fast(path, t, l, h, "", &Default::default(), &tune);
        line["ms"] = (start.elapsed().as_secs_f64() * 1000.).round().into();
        line["MB"] = (tune.stats.bytes.load(Relaxed) as f64 / 1e6).into();
        line["lecturas"] = tune.stats.reads.load(Relaxed).into();
        match pcm {
            Ok(pcm) if *mode == "comparar" => {
                let (a, read, _) = current(path, t, l, h)?;
                let (lag, rms) = difference(&a, &pcm);
                line["MB_actual"] = (read as f64 / 1e6).into();
                line["n"] = serde_json::json!([a.len(), pcm.len()]);
                line["desfase"] = lag.into();
                line["rms"] = rms.into();
            }
            Ok(_) => {}
            Err(e) => line["vuelta_atras"] = e.to_string().into(),
        }
        println!("{line}");
    }
    Ok(())
}
