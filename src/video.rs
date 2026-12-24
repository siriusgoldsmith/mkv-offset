use crate::{
    lang::say,
    probe::{Video, command},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Read,
    path::Path,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

pub struct Frame {
    pub rgba: Vec<u8>,
    pub w: usize,
    pub h: usize,
    pub pts: f64,
    pub hdr: bool,
    pub tonemapped: bool,
}

pub fn dimensions(v: &Video, t: f64, width: usize) -> Result<(usize, bool)> {
    ensure!(
        t.is_finite() && (1..=8192).contains(&width) && v.width > 0 && v.height > 0,
        say!(
            "Tiempo o dimensiones inválidos",
            "Invalid time or dimensions"
        )
    );
    let (a, b) = v.sample_aspect_ratio;
    let h = 2
        * ((width as f64 * v.height as f64 * b as f64 / (2. * v.width as f64 * a as f64))
            .round()
            .max(1.) as usize)
            .min(8193);
    ensure!(
        h <= 16384 && h * width <= 32_000_000,
        say!("Imagen demasiado grande", "Image too large")
    );
    let hdr = matches!(v.color_transfer.as_str(), "smpte2084" | "arib-std-b67");
    Ok((h, hdr))
}
pub fn tone_filter(tonemapped: bool) -> &'static str {
    if tonemapped {
        ",zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv444p"
    } else {
        ""
    }
}
pub fn grab(path: &Path, v: &Video, t: f64, width: usize) -> Result<Frame> {
    let (h, hdr) = dimensions(v, t, width)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let attempt = |tonemapped: bool| -> Result<Frame> {
        // Seek in absolute container time. Keep preroll and select on original timestamps.
        let seek = (t - 0.25).max(v.start_time.min(0.));
        let tone = tone_filter(tonemapped);
        let filter = format!(
            "select='gte(t,{t})',trim=end_frame=1,showinfo=checksum=0,scale={width}:{h}:flags=bilinear,setsar=1{tone}"
        );
        let mut child = command("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-nostats",
                "-copyts",
                "-seek_timestamp",
                "1",
                "-ss",
                &seek.to_string(),
                "-noaccurate_seek",
                "-noautorotate",
                "-i",
            ])
            .arg(path)
            .args([
                "-map",
                &format!("0:v:{}", v.ordinal),
                "-frames:v",
                "1",
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &filter,
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| say!("No se pudo iniciar ffmpeg", "Could not start ffmpeg"))?;
        fn drain(
            mut pipe: impl Read + Send + 'static,
        ) -> thread::JoinHandle<std::io::Result<Vec<u8>>> {
            thread::spawn(move || {
                let mut data = vec![];
                pipe.read_to_end(&mut data)?;
                Ok(data)
            })
        }
        let out = drain(child.stdout.take().unwrap());
        let err = drain(child.stderr.take().unwrap());
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!(say!("ffmpeg superó 10 s", "ffmpeg took more than 10 s"))
            }
            thread::sleep(Duration::from_millis(5));
        };
        let rgba = out.join().unwrap()?;
        let log = err.join().unwrap()?;
        let log = String::from_utf8_lossy(&log);
        ensure!(
            status.success(),
            "ffmpeg: {}",
            log.lines()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        );
        ensure!(
            rgba.len() == width * h * 4,
            say!("Sin fotograma en {t:.3} s", "No frame at {t:.3} s")
        );
        // Integer ticks avoid the limited significant digits of pts_time.
        let mut base = None;
        for line in log.lines().filter(|l| l.contains("Parsed_showinfo")) {
            if let Some((_, s)) = line.split_once("config in time_base: ") {
                let (n, d) = s
                    .split(',')
                    .next()
                    .unwrap()
                    .split_once('/')
                    .with_context(|| say!("Base de tiempo inválida", "Invalid time base"))?;
                base = Some((n.parse::<f64>()?, d.parse::<f64>()?));
            }
            if let Some((_, s)) = line.split_once(" pts:") {
                let ticks = s
                    .split_whitespace()
                    .next()
                    .with_context(|| say!("Falta PTS", "Missing PTS"))?
                    .parse::<i64>()?;
                let (n, d) =
                    base.with_context(|| say!("Falta base de tiempo", "Missing time base"))?;
                return Ok(Frame {
                    rgba,
                    w: width,
                    h,
                    pts: ticks as f64 * n / d,
                    hdr,
                    tonemapped,
                });
            }
        }
        bail!(say!(
            "ffmpeg no informó el PTS",
            "ffmpeg did not report the PTS"
        ))
    };
    match attempt(hdr) {
        Err(_) if hdr && Instant::now() < deadline => attempt(false),
        result => result,
    }
}
