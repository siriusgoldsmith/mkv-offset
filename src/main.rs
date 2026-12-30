mod align;
mod cuts;
mod decode;
mod lang;
mod lean;
mod memory;
mod mkv;
mod playback;
mod probe;
mod remux;
mod settings;
mod spectrogram;
mod subs;
mod survey;
mod system;
mod tools;
mod ui;
mod video;
use crate::lang::say;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::path::Path;
fn read(path: &str, index: &str, full: bool, bounds: Vec<(f64, f64)>) -> Result<decode::Audio> {
    let path = Path::new(path);
    let info = probe::probe(path)?;
    let t = info
        .tracks
        .get(index.parse::<usize>()?)
        .with_context(|| say!("Índice de audio inexistente", "No such audio track"))?;
    let p = Default::default();
    if full {
        return decode::load(path, t, info.duration, &p);
    }
    let mut a = decode::Audio::empty(t.start, t.end.unwrap_or(info.duration));
    let mut wanted = vec![false; a.blocks.len()];
    for b in bounds {
        wanted[a.indices(b)].fill(true)
    }
    let mut i = 0;
    while i < wanted.len() {
        if !wanted[i] {
            i += 1;
            continue;
        }
        let first = i;
        while i < wanted.len() && wanted[i] && i - first < 18 {
            i += 1
        }
        a.fill(path, t, first..i, &p)?;
    }
    Ok(a)
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|s| s == "--version") {
        println!("mkv-offset {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    lang::set(settings::Settings::open().lang);
    if args.first().is_some_and(|s| s == "remux") {
        return remux::cli(&args);
    }
    if matches!(
        args.first().map(String::as_str),
        Some("cues" | "measure-subs")
    ) {
        return subs_cli(&args);
    }
    if args.first().is_some_and(|s| s == "measure-all") {
        return survey::cli(&args);
    }
    if args.first().is_some_and(|s| s == "leanbench") {
        return lean::bench::bench(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "playbench") {
        ensure!(
            args.len() == 4 || (args.len() == 6 && args[4] == "--width"),
            say!(
                "playbench archivo t segundos [--width 500]",
                "playbench file t seconds [--width 500]"
            )
        );
        return playback::playbench(
            Path::new(&args[1]),
            args[2].parse()?,
            args[3].parse()?,
            args.get(5).map_or(Ok(500), |s| s.parse())?,
        );
    }
    if args.first().is_some_and(|s| s == "frame") {
        ensure!(
            args.len() == 4 || (args.len() == 6 && args[4] == "--width"),
            say!(
                "frame archivo t salida.ppm [--width 640]",
                "frame file t output.ppm [--width 640]"
            )
        );
        let path = Path::new(&args[1]);
        let v = probe::probe(path)?
            .video
            .with_context(|| say!("Sin video", "No video"))?;
        let t = args[2].parse()?;
        let f = video::grab(path, &v, t, args.get(5).map_or(Ok(640), |s| s.parse())?)?;
        let mut ppm = format!("P6\n{} {}\n255\n", f.w, f.h).into_bytes();
        for pixel in f.rgba.as_chunks::<4>().0 {
            ppm.extend_from_slice(&pixel[..3]);
        }
        std::fs::write(&args[3], ppm)?;
        println!(
            "{}",
            json!({"t":t,"pts":f.pts,"w":f.w,"h":f.h,"hdr":f.hdr,"tonemapped":f.tonemapped})
        );
        return Ok(());
    }
    if args.first().map(String::as_str) != Some("measure") {
        return ui::run(args);
    }
    ensure!(
        args.len() >= 7,
        "measure A.mkv 0 B.mkv 0 --at 30 [--window 60] [--range 10] [--full]"
    );
    let (mut window, mut range, mut times) = (60., 10., vec![]);
    let full = args[5..].iter().any(|v| v == "--full");
    let opts: Vec<_> = args[5..].iter().filter(|v| *v != "--full").collect();
    for kv in opts.chunks(2) {
        let v = kv
            .get(1)
            .with_context(|| say!("Falta valor", "Missing value"))?
            .parse::<f64>()?;
        match kv[0].as_str() {
            "--window" => window = v,
            "--range" => range = v,
            "--at" => times.push(v),
            _ => anyhow::bail!(say!("Opción desconocida: {}", "Unknown option: {}", kv[0])),
        }
    }
    ensure!(!times.is_empty(), say!("Falta --at", "Missing --at"));
    ensure!(
        (0.1..=3600.).contains(&window)
            && (0.001..=300.).contains(&range)
            && times.iter().all(|v| v.is_finite()),
        say!(
            "Tiempo, ventana o rango inválido",
            "Invalid time, window or range"
        )
    );
    let start = std::time::Instant::now();
    let bounds = |i: usize| {
        times
            .iter()
            .map(|&t| align::needed(t, window, range, 0.)[i])
            .collect()
    };
    let a = read(&args[1], &args[2], full, bounds(0))?;
    let b = read(&args[3], &args[4], full, bounds(1))?;
    let decode_s = start.elapsed().as_secs_f64();
    let mut points = vec![];
    let mut pairs = vec![];
    for t in times {
        let (d, c) = align::auto_align(&a, &b, t, window, range, 0.)?;
        points.push(json!({"at_s":t,"offset_ms":d,"confidence":c}));
        pairs.push((t, d));
    }
    println!(
        "{}",
        json!({"decode_s":decode_s,"points":points,"drift":align::drift_fit(&pairs)})
    );
    Ok(())
}

fn subtitles(file: &str, selector: Option<&String>) -> Result<(subs::Cues, probe::Sub)> {
    let path = Path::new(file);
    let idx = path.with_extension("idx");
    let path = if path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("sub"))
        && idx.exists()
    {
        &idx
    } else {
        path
    };
    let i = selector.map_or(Ok(0), |s| {
        s.strip_prefix("s:")
            .with_context(|| say!("Se esperaba s:N", "Expected s:N"))?
            .parse::<usize>()
            .with_context(|| say!("Índice inválido", "Invalid index"))
    })?;
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let sub = if matches!(ext.as_str(), "srt" | "vtt" | "ass" | "ssa") {
        ensure!(i == 0, say!("Pista inexistente", "No such track"));
        probe::Sub {
            codec: ext,
            ..Default::default()
        }
    } else {
        probe::probe(path)?
            .subs
            .get(i)
            .with_context(|| say!("Pista inexistente", "No such track"))?
            .clone()
    };
    let mut out = None;
    subs::load(path, &sub, &Default::default(), &mut |c| out = Some(c))?;
    Ok((
        out.with_context(|| say!("Sin subtítulos", "No subtitles"))?,
        sub,
    ))
}
fn subs_cli(args: &[String]) -> Result<()> {
    let start = std::time::Instant::now();
    if args[0] == "cues" {
        ensure!(
            (2..=3).contains(&args.len()),
            say!("cues archivo [s:N]", "cues file [s:N]")
        );
        let (c, sub) = subtitles(&args[1], args.get(2))?;
        let row = |x: &subs::Cue| json!({"start":x.start,"end":x.end,"text":x.text});
        println!(
            "{}",
            json!({"track":{"count":sub.count,"index":sub.index,"codec":sub.codec,"language":sub.language,"title":sub.title,"default":sub.default,"forced":sub.forced,"image":sub.image()},"n":c.list.len(),"image":c.image,"charset":c.charset,"first":c.list.iter().take(3).map(row).collect::<Vec<_>>(),"last":c.list.last().map(row),"read_s":start.elapsed().as_secs_f64()})
        );
        return Ok(());
    }
    ensure!(
        args.len() >= 4,
        "measure-subs A a:N|s:N B [s:N] [--at s] [--window 600] [--range 60]"
    );
    let sel = args.get(4).filter(|s| s.starts_with("s:"));
    let mut opts = args[4 + usize::from(sel.is_some())..].iter();
    let (mut at, mut window, mut range) = (None, 600., 60.);
    while let Some(key) = opts.next() {
        let val = opts
            .next()
            .with_context(|| say!("Falta valor", "Missing value"))?
            .parse::<f64>()?;
        ensure!(val.is_finite(), say!("Valor inválido", "Invalid value"));
        match key.as_str() {
            "--at" => at = Some(val),
            "--window" => window = val,
            "--range" => range = val,
            _ => anyhow::bail!(say!("Opción desconocida", "Unknown option")),
        }
    }
    let (b, _) = subtitles(&args[3], sel)?;
    let path = Path::new(&args[1]);
    let calc;
    let m = if let Some(i) = args[2].strip_prefix("a:") {
        let info = probe::probe(path)?;
        let t = info
            .tracks
            .get(i.parse::<usize>()?)
            .with_context(|| say!("Audio inexistente", "No such audio track"))?;
        let lo = (at.unwrap_or(window / 2.) - window / 2.).max(0.);
        let a = subs::speech(
            path,
            t,
            (lo, (lo + window).min(t.end.unwrap_or(info.duration))),
            &Default::default(),
        )?;
        calc = std::time::Instant::now();
        subs::align_speech(&a, &b, range, 0.)?
    } else {
        let (a, _) = subtitles(&args[1], args.get(2))?;
        calc = std::time::Instant::now();
        subs::align(&a, &b)?
    };
    let (num, den) = subs::RATIOS
        .into_iter()
        .find(|&(n, d)| n as f64 / d as f64 == m.r)
        .with_context(|| say!("Razón desconocida", "Unknown ratio"))?;
    let segments = m
        .segments
        .iter()
        .map(|s| json!({"from":s.from,"to":s.to,"offset_ms":s.offset_ms,"confidence":s.confidence}))
        .collect::<Vec<_>>();
    println!(
        "{}",
        json!({"r":m.r,"ratio":format!("{num}/{den}"),"d_ms":m.d_ms,"confidence":m.confidence,"segments":segments,"read_s":(calc-start).as_secs_f64(),"calc_s":calc.elapsed().as_secs_f64()})
    );
    Ok(())
}
