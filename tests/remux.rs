use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "remux-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn run(a: &Path, b: &Path, out: &Path) -> std::process::Output {
    run_with(a, b, out, &[])
}
fn run_with(a: &Path, b: &Path, out: &Path, extra: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mkv-offset"))
        .arg("remux")
        .arg(a)
        .arg(b)
        .args(["--offset", "-2500.5", "--tracks", "a:0", "-o"])
        .arg(out)
        .args(extra)
        .output()
        .unwrap()
}
#[test]
#[ignore = "Requiere mkvmerge y testdata"]
fn remux_quita() {
    let d = Dir::new();
    let (a, b) = (
        Path::new("testdata/A.mkv"),
        Path::new("testdata/B1_plus2500.mkv"),
    );
    let out = d.0.join("salida.mkv");
    for wrong in [
        &["--drop"][..],
        &["--drop", ""],
        &["--drop", "a:9"],
        &["--drop", "a:1,"],
        &["--drop", "a1"],
        &["--drop", "v:0"],
        &["--drop", "a:1,a:1"],
        &["--drop", "a:1", "--drop", "a:0"],
        &["--dorp", "a:1"],
    ] {
        let r = run_with(a, b, &out, wrong);
        assert!(!r.status.success(), "{wrong:?}");
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 0, "{wrong:?}");
    }
    let audios = |drop: &[&str], name: &str| {
        let out = d.0.join(name);
        let r = run_with(a, b, &out, drop);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let r = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "a"])
            .args(["-show_entries", "stream=codec_name", "-of", "csv=p=0"])
            .arg(out)
            .output()
            .unwrap();
        let text = String::from_utf8(r.stdout).unwrap();
        text.split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(audios(&[], "todo.mkv"), ["ac3", "eac3", "flac"]);
    assert_eq!(audios(&["--drop", "a:0"], "menos.mkv"), ["eac3", "flac"]);
}
#[test]
#[ignore = "Requiere mkvmerge y testdata"]
fn remux_largo() {
    let d = Dir::new();
    // En Linux el nombre de una carpeta no puede pasar de 255 bytes.
    let n = if cfg!(windows) { 128 } else { 127 };
    let folder = d.0.join("á [con espacios]".repeat(9)).join("ñ".repeat(n));
    fs::create_dir_all(&folder).unwrap();
    let out = folder.join("película [2].mkv");
    let r = run(
        Path::new("testdata/A.mkv"),
        Path::new("testdata/B1_plus2500.mkv"),
        &out,
    );
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let v: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    assert_eq!(v["offset_ms"], -2501);
    assert_eq!(v["output"], out.to_str().unwrap());
    assert_eq!(v["tracks"].as_array().unwrap().len(), 1);
    assert!(out.metadata().unwrap().len() > 0);
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
}
#[test]
#[ignore = "Requiere mkvmerge y testdata"]
#[cfg(target_os = "linux")]
fn remux_nombres_sin_idioma() {
    for lang in [None, Some("C"), Some("es_CL.UTF-8")] {
        let d = Dir::new();
        let [a, b, out] = [
            "Qué? Parte 1: ñandú 日本語.mkv",
            "B: \\ «ñ» *.mkv",
            "Qué? Parte 1: ñandú 日本語 (sincronizado).mkv",
        ]
        .map(|n| d.0.join(n));
        fs::copy("testdata/S_B.mkv", &a).unwrap();
        fs::copy("testdata/B2_minus800.mkv", &b).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_mkv-offset"));
        for name in ["LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE", "LC_MESSAGES"] {
            c.env_remove(name);
        }
        if let Some(lang) = lang {
            c.env("LANG", lang);
        }
        // Sin ajustes: el idioma sale de las variables.
        c.env("XDG_DATA_HOME", &d.0).arg("remux").arg(&a).arg(&b);
        c.args(["--offset", "100", "--tracks", "a:0", "-o"])
            .arg(&out);
        let r = c.output().unwrap();
        let error = String::from_utf8_lossy(&r.stderr);
        assert!(r.status.success(), "{lang:?}: {error}");
        let spanish = lang == Some("es_CL.UTF-8");
        assert_eq!(error.contains("Completado"), spanish, "{lang:?}: {error}");
        assert!(out.metadata().unwrap().len() > 0);
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 3);
    }
}
#[test]
#[ignore = "Requiere mkvmerge y testdata"]
fn remux_protege() {
    let d = Dir::new();
    let [a, b, c] = ["A.mkv", "B.mkv", "C.mkv"].map(|n| d.0.join(n));
    fs::copy("testdata/A.mkv", &a).unwrap();
    fs::copy("testdata/B1_plus2500.mkv", &b).unwrap();
    fs::write(&c, b"intacto").unwrap();
    let snapshot = |p: &Path| {
        let m = p.metadata().unwrap();
        (m.len(), m.modified().unwrap(), fs::read(p).unwrap())
    };
    let paths = [&a, &b, &c];
    let before = paths.map(|p| snapshot(p));
    for p in paths {
        assert!(!run(&a, &b, p).status.success())
    }
    assert!(before == paths.map(|p| snapshot(p)));
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 3);
}
