use serde_json::Value;
use std::{path::Path, process::Command};

fn run(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_mkv-offset"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn measure(a: &str, b: &str) -> Value {
    run(&[
        "measure-subs",
        "testdata/S_A.mkv",
        a,
        &format!("testdata/{b}"),
    ])
}
fn near(v: &Value, n: f64, tol: f64) {
    assert!((v.as_f64().unwrap() - n).abs() <= tol, "{v} frente a {n}");
}
#[test]
#[ignore = "Requiere FFmpeg y generate_subs.py"]
fn formatos() {
    for b in [
        "S_B.mkv",
        "S_cp1252.srt",
        "S_B.ass",
        "S_B.vtt",
        "S_B.sup",
        "S_pgs.mkv",
    ] {
        let path = format!("testdata/{b}");
        if b == "S_pgs.mkv" && !Path::new(&path).exists() {
            continue;
        }
        let cues = run(&["cues", &path]);
        assert_eq!(cues["n"], 140);
        assert_eq!(cues["image"], matches!(b, "S_B.sup" | "S_pgs.mkv"));
        if b == "S_cp1252.srt" {
            assert_eq!(cues["charset"], "CP1252");
            assert!(cues["first"][0]["text"].as_str().unwrap().contains("ñandú"))
        }
        for a in ["s:0", "s:1"] {
            let v = measure(a, b);
            near(&v["d_ms"], 3700., 25.);
            assert_eq!(v["r"], 1.);
            assert!(v["confidence"].as_f64().unwrap() > 0.7);
            assert_eq!(v["segments"].as_array().unwrap().len(), 0);
        }
    }
}
#[test]
#[ignore = "Requiere FFmpeg y generate_subs.py"]
fn velocidad_y_cortes() {
    let v = measure("s:0", "S_pal.srt");
    near(&v["d_ms"], -7300., 25.);
    assert_eq!(v["ratio"], "25025/24000");
    near(&v["r"], 25025. / 24000., f64::EPSILON);
    let v = measure("s:0", "S_corte.srt");
    let s = v["segments"].as_array().unwrap();
    assert_eq!(s.len(), 2);
    near(&s[0]["offset_ms"], 2000., 25.);
    near(&s[1]["offset_ms"], 5000., 25.);
    near(&s[1]["from"], 450., 15.);
    assert_eq!(s[0]["to"], s[1]["from"]);
}
#[test]
#[ignore = "Requiere FFmpeg y generate_subs.py"]
fn canal_central() {
    let v = measure("a:0", "S_B.mkv");
    near(&v["d_ms"], 3700., 150.);
    assert_eq!(v["r"], 1.);
}
