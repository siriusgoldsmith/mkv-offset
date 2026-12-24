//! Crea MKV de verdad y mide en ellos, con el propio programa, la pista agregada.
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
};
const EXE: &str = env!("CARGO_BIN_EXE_mkv-offset");
struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("mkv-offset-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn run(args: &[&str]) -> Value {
    let out = Command::new(EXE).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn identify(path: &Path) -> Value {
    let out = Command::new(r"C:\Program Files\MKVToolNix\mkvmerge.exe")
        .arg("-J")
        .arg(path)
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}
fn create(a: &str, b: &str, offset: f64, tracks: &str, out: &Path) -> Value {
    run(&[
        "remux",
        a,
        b,
        "--offset",
        &offset.to_string(),
        "--tracks",
        tracks,
        "-o",
        out.to_str().unwrap(),
    ])
}
const A: &str = "testdata/A.mkv";
// Códec, archivo, pista de audio y offset verdadero frente a A.
const AUDIO: [(&str, &str, &str, f64); 6] = [
    ("AC-3", "testdata/B3_start500.mkv", "a:0", -500.),
    ("E-AC-3", "testdata/A.mkv", "a:1", 0.),
    ("DTS", "testdata/C_dts_plus1000.mkv", "a:0", 989.33),
    ("TrueHD", "testdata/C_truehd_minus250.mkv", "a:0", -250.),
    ("AAC", "testdata/B2_minus800.mkv", "a:0", -800.),
    ("FLAC", "testdata/B1_plus2500.mkv", "a:0", 2500.),
];
fn audio(offsets: &[f64]) {
    let dir = Dir::new(&format!("sincronia{}", offsets[0]));
    for (codec, file, track, real) in AUDIO {
        // El primero es el offset medido: debe quedar en 0. Los demás desplazan a propósito.
        for (k, shift) in offsets.iter().enumerate() {
            let offset = if *shift == 0. { real } else { *shift };
            let out = dir.0.join(format!("{codec} {k}.mkv"));
            create(A, file, offset, track, &out);
            // Ventana corta: al adelantar TrueHD, el programa lee corrido el primer tramo del archivo.
            let m = run(&[
                "measure",
                out.to_str().unwrap(),
                "0",
                out.to_str().unwrap(),
                "2",
                "--at",
                "30",
                "--at",
                "150",
                "--at",
                "270",
                "--window",
                "20",
                "--range",
                "5",
            ]);
            let error: Vec<f64> = m["points"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["offset_ms"].as_f64().unwrap() - (real - offset))
                .collect();
            println!("{codec:7} offset {offset:+8.2} → error {error:.2?} ms");
            assert!(
                error.iter().all(|e| e.abs() <= 2.),
                "{codec} {offset} {error:?}"
            );
            std::fs::remove_file(out).unwrap();
        }
    }
}
#[test]
#[ignore = "Requiere mkvmerge, ffmpeg y testdata"]
fn sincronia_medida() {
    audio(&[0.]);
}
#[test]
#[ignore = "Requiere mkvmerge, ffmpeg y testdata"]
fn sincronia_adelantando() {
    audio(&[-1234., -47.]);
}
#[test]
#[ignore = "Requiere mkvmerge, ffmpeg y testdata"]
fn sincronia_retrasando() {
    audio(&[1777., 23.]);
}
#[test]
#[ignore = "Requiere mkvmerge, ffmpeg y testdata"]
fn sincronia_subtitulos() {
    let dir = Dir::new("sincronia-subs");
    let a = "testdata/S_A.mkv";
    for (file, track) in [
        ("testdata/S_B.mkv", "s:0"),
        ("testdata/S_cp1252.srt", "s:0"),
        ("testdata/S_B.ass", "s:0"),
        ("testdata/S_B.vtt", "s:0"),
        ("testdata/S_B.sup", "s:0"),
        ("testdata/S_pgs.mkv", "s:0"),
    ] {
        let before = run(&["cues", file, track]);
        for offset in [3700., -9000.] {
            let out = dir.0.join("subs.mkv");
            create(a, file, offset, track, &out);
            let path = out.to_str().unwrap();
            let after = run(&["cues", path, "s:2"]);
            let last = |v: &Value| v["last"]["start"].as_f64().unwrap();
            let error = (last(&after) - last(&before)) * 1000. - offset;
            println!("{file} {offset:+} → {error:+.2} ms");
            assert!(error.abs() <= 1.);
            if offset > 0. {
                assert_eq!(after["n"], before["n"]);
                // Los acentos sobreviven a la conversión de codificación.
                assert_eq!(after["first"][0]["text"], before["first"][0]["text"]);
                let m = run(&["measure-subs", path, "s:0", path, "s:2"]);
                println!("  medido {} ms", m["d_ms"]);
                assert!(m["d_ms"].as_f64().unwrap().abs() <= 2.);
            }
            std::fs::remove_file(&out).unwrap();
        }
    }
    // Velocidad PAL: los tiempos se estiran.
    let out = dir.0.join("pal.mkv");
    run(&[
        "remux",
        a,
        "testdata/S_pal.srt",
        "--offset",
        "-7300",
        "--ratio",
        "25025/24000",
        "--tracks",
        "s:0",
        "-o",
        out.to_str().unwrap(),
    ]);
    let path = out.to_str().unwrap();
    let m = run(&["measure-subs", path, "s:0", path, "s:2"]);
    println!("PAL medido r {} d {} ms", m["r"], m["d_ms"]);
    assert_eq!(m["r"], 1.);
    assert!(m["d_ms"].as_f64().unwrap().abs() <= 2.);
}
/// Pistas, capítulos, adjuntos y título de A quedan iguales; A y B no cambian.
#[test]
#[ignore = "Requiere mkvmerge, ffmpeg y testdata"]
fn a_queda_igual() {
    let dir = Dir::new("igual");
    let mkvmerge = r"C:\Program Files\MKVToolNix\mkvmerge.exe";
    let chapters = dir.0.join("cap.txt");
    std::fs::write(&chapters, "CHAPTER01=00:00:00.000\nCHAPTER01NAME=Inicio\nCHAPTER02=00:02:00.000\nCHAPTER02NAME=Medio\n").unwrap();
    let font = dir.0.join("fuente.ttf");
    std::fs::write(&font, b"no es una fuente de verdad").unwrap();
    let a = dir.0.join("A con todo.mkv");
    let b = dir.0.join("B con fuente.mkv");
    let mut cmd = Command::new(mkvmerge);
    cmd.arg("-o")
        .arg(&a)
        .args(["--title", "Película", "--chapters"]);
    cmd.arg(&chapters).arg("--attach-file").arg(&font);
    cmd.args([
        "--language",
        "2:es-419",
        "--track-name",
        "2:Latino",
        "--default-track-flag",
        "1:1",
        "--default-track-flag",
        "2:0",
        "--forced-display-flag",
        "2:1",
    ]);
    assert!(cmd.arg(A).status().unwrap().success());
    let mut cmd = Command::new(mkvmerge);
    cmd.arg("-o").arg(&b).args([
        "--title",
        "Otro",
        "--attachment-name",
        "otra.ttf",
        "--attach-file",
    ]);
    assert!(
        cmd.arg(&font)
            .arg("testdata/S_B.ass")
            .status()
            .unwrap()
            .success()
    );
    let state = |p: &Path| {
        let m = std::fs::metadata(p).unwrap();
        (m.len(), m.modified().unwrap(), std::fs::read(p).unwrap())
    };
    let before = [state(&a), state(&b)];
    let out = dir.0.join("salida.mkv");
    create(a.to_str().unwrap(), b.to_str().unwrap(), 3700., "s:0", &out);
    assert!([state(&a), state(&b)] == before);
    let (old, new) = (identify(&a), identify(&out));
    let tracks = |v: &Value, n: usize| -> Vec<Value> {
        v["tracks"].as_array().unwrap()[..n]
            .iter()
            .map(|t| {
                let mut t = t.clone();
                let p = t["properties"].as_object_mut().unwrap();
                // Estadísticas e índice: mkvmerge los calcula de nuevo.
                p.retain(|k, _| !k.starts_with("tag_") && k != "num_index_entries");
                t
            })
            .collect()
    };
    let n = old["tracks"].as_array().unwrap().len();
    assert_eq!(new["tracks"].as_array().unwrap().len(), n + 1);
    assert_eq!(tracks(&new, n), tracks(&old, n));
    assert_eq!(new["chapters"], old["chapters"]);
    assert_eq!(new["attachments"][0], old["attachments"][0]);
    // El subtítulo ASS trae su fuente.
    assert_eq!(new["attachments"][1]["file_name"], "otra.ttf");
    assert_eq!(
        new["container"]["properties"]["title"],
        old["container"]["properties"]["title"]
    );
}
