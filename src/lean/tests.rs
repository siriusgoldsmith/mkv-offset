use super::{
    bench::{current, difference},
    *,
};
use crate::{
    decode::{Progress, fast, load_range},
    probe::probe,
};

pub struct Temp(pub PathBuf);
impl Temp {
    pub fn new(name: &str, data: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("lean-{}-{name}.mkv", std::process::id()));
        std::fs::write(&path, data).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
/// Inicio, posición y tamaño de los datos de cada clúster.
fn clusters(data: &[u8]) -> Vec<(usize, usize, usize)> {
    let mut f = std::io::Cursor::new(data);
    let (_, p, n) = header(&mut f, 0).unwrap();
    let mut pos = header(&mut f, p + n).unwrap().1;
    let mut out = Vec::new();
    while pos < data.len() as u64 {
        let (id, p, n) = header(&mut f, pos).unwrap();
        if id == CLUSTER {
            out.push((pos as usize, p as usize, n as usize));
        }
        pos = p + n;
    }
    out
}
fn same(path: &Path, t: &Track, t0: f64, secs: f64) {
    let l = ((t0 - t.start) * 8000.).round() as usize;
    let h = l + (secs * 8000.) as usize;
    let a = current(path, t, l, h).unwrap().0;
    let b = fast(path, t, l, h, "", &Default::default(), &Default::default()).unwrap();
    let (lag, rms) = difference(&a, &b);
    println!(
        "{path:?} {} {t0:.3}+{secs} n={}/{} lag={lag} rms={rms:e}",
        t.codec,
        a.len(),
        b.len()
    );
    assert!(a.len() == b.len() && a.len() > 8000);
    assert!(lag == 0 && rms < 0.01);
}
fn tracks(name: &str) {
    let path = PathBuf::from(format!("testdata/{name}.mkv"));
    let info = probe(&path).unwrap();
    for t in &info.tracks {
        let end = t.end.unwrap_or(info.duration);
        for t0 in [t.start, t.start + 1.5, 3.25, 61.7, 150.123, 222.2, end - 9.] {
            same(&path, t, t0, 8.);
        }
        // Hasta la última muestra.
        same(&path, t, end - 5., 5.);
    }
}
macro_rules! codecs {
    ($($id:ident $name:literal),*) => {$(
        #[test]
        #[ignore = "Requiere ffmpeg y testdata"]
        fn $id() { tracks($name) }
    )*};
}
codecs!(ac3_eac3 "A", flac "B1_plus2500", aac "B2_minus800", ac3_start "B3_start500",
    ac3_pal "B4_pal_drift", dts "C_dts_plus1000", truehd "C_truehd_minus250");

#[derive(Clone, Copy, Debug)]
enum Lacing {
    No,
    Xiph,
    Fixed,
    Ebml,
}
type Frames = Vec<(i64, Vec<u8>)>;
/// Info, TrackEntry y cuadros con su tiempo de la primera pista de audio.
fn frames(path: &str) -> (Vec<u8>, Vec<u8>, Frames) {
    let data = std::fs::read(path).unwrap();
    let (_, map) = metadata(&mut std::io::Cursor::new(&data)).unwrap();
    let entry = children(&map[&TRACKS])
        .map(|x| x.unwrap())
        .find(|(id, x)| *id == 0xae && num(x, 0x83).unwrap() == 2)
        .unwrap()
        .1
        .to_vec();
    let number = num(&entry, 0xd7).unwrap();
    let mut out = Vec::new();
    for (_, p, n) in clusters(&data) {
        let body = &data[p..p + n];
        let base = num(body, 0xe7).unwrap() as i64;
        for item in children(body) {
            let (id, v) = item.unwrap();
            let mut b = match id {
                0xa3 => v,
                0xa0 => get(v, 0xa1).unwrap(),
                _ => continue,
            };
            if vint(&mut b, false).unwrap() == number {
                assert_eq!(b[2] & 6, 0);
                let t = base + i16::from_be_bytes([b[0], b[1]]) as i64;
                out.push((t, b[3..].to_vec()));
            }
        }
    }
    (map[&INFO].clone(), entry, out)
}
fn joined(items: &[(u64, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (id, v) in items {
        element(&mut out, *id, v);
    }
    out
}
/// Bloque con varios cuadros según el agrupado pedido.
fn laced(head: [u8; 3], key: u8, lacing: Lacing, packed: &[Vec<u8>]) -> Vec<u8> {
    let last = packed.len() - 1;
    let mut lace = vec![last as u8];
    let flag = match lacing {
        Lacing::No => unreachable!(),
        Lacing::Fixed => {
            assert!(packed.iter().all(|f| f.len() == packed[0].len()));
            4
        }
        Lacing::Xiph => {
            for f in &packed[..last] {
                lace.extend(std::iter::repeat_n(255, f.len() / 255));
                lace.push((f.len() % 255) as u8);
            }
            2
        }
        Lacing::Ebml => {
            if last > 0 {
                lace.extend((packed[0].len() as u16 | 0x4000).to_be_bytes());
            }
            for i in 1..last {
                // Diferencia con signo en tres bytes.
                let d = packed[i].len() as i64 - packed[i - 1].len() as i64;
                let d = (d + (1 << 20) - 1) as u32 | 0x20_0000;
                lace.extend(&d.to_be_bytes()[1..]);
            }
            6
        }
    };
    [&head[..], &[key | flag], &lace, &packed.concat()].concat()
}
/// MKV a mano: video falso de 100 KB cada 40 ms y el audio en grupos de cuatro cuadros.
/// `zlib`: compresión de cada cuadro, o eliminación de cabecera si es falso.
fn build(source: &str, lacing: Lacing, zlib: Option<bool>, group: bool) -> Vec<u8> {
    let (info, mut entry, frames) = frames(source);
    let number = num(&entry, 0xd7).unwrap() as u8 | 0x80;
    let strip = frames[0].1[..2].to_vec();
    if let Some(zlib) = zlib {
        let mut c = if zlib {
            joined(&[(0x4254, &[0])])
        } else {
            joined(&[(0x4254, &[3]), (0x4255, &strip)])
        };
        for id in [0x5034, 0x6240, 0x6d80] {
            c = joined(&[(id, &c)]);
        }
        entry.extend(c);
    }
    let video = joined(&[
        (0xd7, &[9]),
        (0x73c5, &[9]),
        (0x83, &[1]),
        (0x86, b"V_MPEG2"),
        (0xe0, &joined(&[(0xb0, &[160]), (0xba, &[90])])),
    ]);
    let mut bodies: Vec<(i64, Vec<u8>)> = Vec::new();
    let mut shown = -1000;
    for x in frames.chunks(4).filter(|x| x[0].0 < 60_000) {
        let t = x[0].0;
        if bodies.last().is_none_or(|b| t - b.0 >= 2000) {
            bodies.push((t, joined(&[(0xe7, &t.to_be_bytes())])));
        }
        let (base, body) = bodies.last_mut().unwrap();
        let head = |track: u8, t: i64| {
            let [a, b] = ((t - *base) as i16).to_be_bytes();
            [track, a, b]
        };
        if t - shown >= 40 {
            shown = t;
            let mut b = [&head(0x89, t)[..], &[0x80]].concat();
            // Relleno que parece SimpleBlock: leerlo como estructura daría un error.
            b.resize(100_000, 0xa3);
            element(body, 0xa3, &b);
        }
        let packed: Vec<Vec<u8>> = x
            .iter()
            .map(|(_, f)| match zlib {
                None => f.clone(),
                Some(false) => f.strip_prefix(&strip[..]).unwrap().to_vec(),
                Some(true) => {
                    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
                    z.write_all(f).unwrap();
                    z.finish().unwrap()
                }
            })
            .collect();
        if let Lacing::No = lacing {
            for ((t, _), f) in x.iter().zip(&packed) {
                element(body, 0xa3, &[&head(number, *t)[..], &[0x80], f].concat());
            }
        } else if group {
            // Un Void delante obliga a buscar el bloque dentro del grupo.
            let b = laced(head(number, t), 0, lacing, &packed);
            element(body, 0xa0, &joined(&[(0xec, &[0; 5]), (0xa1, &b)]));
        } else {
            element(body, 0xa3, &laced(head(number, t), 0x80, lacing, &packed));
        }
    }
    let mut seg = joined(&[
        (INFO, &info),
        (TRACKS, &joined(&[(0xae, &video), (0xae, &entry)])),
    ]);
    // Solo el video, como mkvmerge. Las posiciones ocupan siempre 8 bytes.
    let cues = |start: usize| {
        let mut pos = start as u64;
        let mut c = Vec::new();
        for (t, body) in &bodies {
            let place = joined(&[(0xf7, &[9]), (0xf1, &pos.to_be_bytes())]);
            element(
                &mut c,
                0xbb,
                &joined(&[(0xb3, &t.to_be_bytes()), (0xb7, &place)]),
            );
            pos += body.len() as u64 + 12;
        }
        joined(&[(CUES, &c)])
    };
    seg.extend(cues(seg.len() + cues(0).len()));
    for (_, body) in &bodies {
        element(&mut seg, CLUSTER, body);
    }
    joined(&[
        (0x1a45dfa3, &joined(&[(0x4282, b"matroska")])),
        (0x18538067, &seg),
    ])
}
fn built(source: &str, name: &str, lacing: Lacing, zlib: Option<bool>, group: bool) {
    let tmp = Temp::new(name, &build(source, lacing, zlib, group));
    let info = probe(&tmp.0).unwrap();
    let original = probe(Path::new(source)).unwrap();
    let t = &info.tracks[0];
    for t0 in [t.start, 21.3, 50.2] {
        same(&tmp.0, t, t0, 7.);
        // Y contra el archivo original, por si ambos métodos leyeran mal el agrupado.
        let read = |p: &Path, t: &Track| load_range(p, t, t0, t0 + 7., &Default::default());
        let a = read(Path::new(source), &original.tracks[0]).unwrap();
        let (lag, rms) = difference(&a, &read(&tmp.0, t).unwrap());
        println!("{name} {lacing:?} contra el original lag={lag} rms={rms:e}");
        assert!(lag == 0 && rms < 0.01);
    }
}
const AC3: &str = "testdata/A.mkv";
const THD: &str = "testdata/C_truehd_minus250.mkv";
#[test]
#[ignore = "Requiere ffmpeg y testdata"]
fn lacing_ac3() {
    built(AC3, "xiph", Lacing::Xiph, None, false);
    built(AC3, "fijo", Lacing::Fixed, None, true);
    built(AC3, "ebml", Lacing::Ebml, None, false);
}
#[test]
#[ignore = "Requiere ffmpeg y testdata"]
fn lacing_variable() {
    // TrueHD: cuadros de tamaños distintos.
    built(THD, "xiph-thd", Lacing::Xiph, None, true);
    built(THD, "ebml-thd", Lacing::Ebml, None, false);
}
#[test]
#[ignore = "Requiere ffmpeg y testdata"]
fn encodings() {
    built(AC3, "zlib", Lacing::No, Some(true), false);
    built(AC3, "cabecera", Lacing::No, Some(false), false);
    built(AC3, "cabecera-ebml", Lacing::Ebml, Some(false), true);
}

#[test]
#[ignore = "Requiere ffmpeg y testdata"]
fn voice_uses_center() {
    let path = Path::new("testdata/C_dts_plus1000.mkv");
    let t = &probe(path).unwrap().tracks[0];
    let (l, h) = (800_000, 840_000);
    let p = Progress::default();
    let voice = crate::decode::voice(path, t, l, h, &p).unwrap();
    assert_eq!(p.lean.load(Relaxed), 1);
    let pan = ",pan=mono|c0=FC";
    let out = crate::decode::aligned(Some(path), t, l, 8000, Some(h), pan)
        .args(["-map", "0:a:0", "-ac", "1", "-ar", "8000"])
        .args(["-f", "s16le", "pipe:1"])
        .output()
        .unwrap()
        .stdout;
    let slow = out.as_chunks::<2>().0.iter();
    assert_eq!(
        voice,
        slow.map(|x| i16::from_le_bytes(*x)).collect::<Vec<_>>()
    );
}

/// Reescribe los tiempos de la pista `number` como si se hubieran redondeado de otra forma.
fn retime(data: &mut [u8], number: u64, time: impl Fn(i64) -> i64) {
    let mut spots = Vec::new();
    for (_, p, n) in clusters(data) {
        let body = &data[p..p + n];
        let base = num(body, 0xe7).unwrap() as i64;
        for item in children(body) {
            let (id, v) = item.unwrap();
            let mut b = match id {
                0xa3 => v,
                0xa0 => get(v, 0xa1).unwrap(),
                _ => continue,
            };
            if vint(&mut b, false).unwrap() == number {
                spots.push((b.as_ptr() as usize - data.as_ptr() as usize, base));
            }
        }
    }
    for (k, (at, base)) in spots.into_iter().enumerate() {
        let rel = i16::try_from(time(k as i64) - base).unwrap();
        data[at..at + 2].copy_from_slice(&rel.to_be_bytes());
    }
}
/// En disco el TrueHD solo sincroniza cada ~128 tramas (testdata, cada 16). Los dos métodos
/// deben coincidir con la decodificación continua, no solo entre sí.
#[test]
#[ignore = "Requiere ffmpeg y testdata"]
fn truehd_sparse_sync() {
    let tmp = Temp::new("sync128", &[]);
    let ok = crate::probe::command("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i", AC3, "-t", "60"])
        .args(["-map", "0:v:0", "-map", "0:a:0", "-c:v", "copy"])
        .args(["-c:a", "truehd", "-strict", "-2", "-max_interval", "128"])
        .arg(&tmp.0)
        .status()
        .unwrap();
    assert!(ok.success());
    let info = probe(&tmp.0).unwrap();
    let t = &info.tracks[0];
    let all = crate::decode::load(&tmp.0, t, 60., &Default::default()).unwrap();
    let mut worst = (0, 0.);
    let mut data = std::fs::read(&tmp.0).unwrap();
    // Una trama dura 5/6 ms. Los sextos de más son los vistos en películas: 3 es redondear.
    for i in 0..12 {
        if i % 4 == 0 {
            retime(&mut data, t.tid as u64 + 1, |k| {
                (5 * k + 3 + i as i64 / 4) / 6
            });
            std::fs::write(&tmp.0, &data).unwrap();
        }
        let l = 24000 + i * 34567;
        let truth: Vec<_> = (l..l + 32000).map(|i| all.pcm(i).unwrap()).collect();
        let slow = current(&tmp.0, t, l, l + 32000).unwrap().0;
        let p = Default::default();
        let lean = fast(&tmp.0, t, l, l + 32000, "", &p, &Default::default()).unwrap();
        for x in [slow, lean] {
            let (lag, rms) = difference(&truth, &x);
            println!("{l} lag={lag} rms={rms:e}");
            worst = (worst.0.max(lag.abs()), f64::max(worst.1, rms));
        }
    }
    assert!(worst.0 == 0 && worst.1 < 0.01, "{worst:?}");
}

/// El tramo pedido sale por la vuelta atrás e igual que con el método actual.
fn falls_back(name: &str, data: &[u8], t0: f64) {
    let tmp = Temp::new(name, data);
    let t = &probe(&tmp.0).unwrap().tracks[0];
    let l = (t0 * 8000.) as usize;
    let e = fast(
        &tmp.0,
        t,
        l,
        l + 80000,
        "",
        &Default::default(),
        &Default::default(),
    )
    .unwrap_err();
    let p = Progress::default();
    let pcm = load_range(&tmp.0, t, t.start + t0, t.start + t0 + 10., &p).unwrap();
    println!("{name}: {e} ({} muestras)", pcm.len());
    assert_eq!(p.lean.load(Relaxed), 0);
    assert_eq!(pcm, current(&tmp.0, t, l, l + 80000).unwrap().0);
}
/// Clúster que contiene el segundo `t`.
pub fn cluster_at(data: &[u8], t: u64) -> (usize, usize, usize) {
    *clusters(data)
        .iter()
        .rfind(|c| num(&data[c.1..c.1 + c.2], 0xe7).unwrap() <= t * 1000)
        .unwrap()
}
/// Declara desconocido el tamaño del clúster: es legal y ffmpeg lo lee bien.
pub fn unknown(data: &mut [u8], c: (usize, usize, usize)) {
    let n = c.1 - c.0 - 4;
    data[c.0 + 4..c.1].fill(255);
    data[c.0 + 4] = 255 >> (n - 1);
}
#[test]
#[ignore = "Requiere ffmpeg y testdata"]
fn damaged() {
    let good = std::fs::read(AC3).unwrap();
    let c = cluster_at(&good, 100);
    falls_back("truncado", &good[..c.1 + c.2 / 2], 60.);
    let mut x = good.clone();
    x[c.1..c.1 + c.2].fill(0);
    falls_back("ceros", &x, 95.);
    let mut x = good.clone();
    unknown(&mut x, c);
    falls_back("desconocido", &x, 95.);
    // Índice roto: el identificador de Cues deja de reconocerse.
    let mut x = good;
    for i in 0..x.len() - 4 {
        if x[i..i + 4] == [0x1c, 0x53, 0xbb, 0x6b] {
            x[i + 3] = 0x6c;
        }
    }
    falls_back("sin-indice", &x, 95.);
}
#[test]
#[ignore = "Requiere ffmpeg y testdata"]
fn cancel() {
    let path = Path::new(AC3);
    let t = &probe(path).unwrap().tracks[0];
    for ms in [0, 20, 60, 120, 200] {
        let p = Progress::default();
        thread::scope(|s| {
            let job = s.spawn(|| load_range(path, t, 0., 290., &p));
            thread::sleep(Duration::from_millis(ms));
            p.stop();
            let start = Instant::now();
            let r = job.join().unwrap();
            println!(
                "{ms} ms: {:?} tras {:?}",
                r.map(|x| x.len()),
                start.elapsed()
            );
            assert!(start.elapsed() < Duration::from_secs(2));
        });
    }
}
#[test]
fn unsupported() {
    let tmp = Temp::new("vacio", &[0; 5000]);
    let mut t = Track {
        codec: "ac3".into(),
        ..Default::default()
    };
    let open = |t: &Track| Feed::open(&tmp.0, t, None, 1., &Default::default()).is_err();
    assert!(open(&t));
    t.codec = "pcm_s16le".into();
    assert!(open(&t));
}
