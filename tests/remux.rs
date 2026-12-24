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
    Command::new(env!("CARGO_BIN_EXE_mkv-offset"))
        .arg("remux")
        .arg(a)
        .arg(b)
        .args(["--offset", "-2500.5", "--tracks", "a:0", "-o"])
        .arg(out)
        .output()
        .unwrap()
}
#[test]
#[ignore = "Requiere mkvmerge y testdata"]
fn remux_largo() {
    let d = Dir::new();
    let folder = d.0.join("á [con espacios]".repeat(9)).join("ñ".repeat(128));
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
