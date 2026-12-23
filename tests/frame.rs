use serde_json::Value;
use std::process::Command;

fn frame(name: &str, t: f64) -> Value {
    let path =
        std::env::temp_dir().join(format!("mkv-offset-{}-{name}-{t}.ppm", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_mkv-offset"))
        .arg("frame")
        .arg(format!("testdata/{name}.mkv"))
        .arg(t.to_string())
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let ppm = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let header = b"P6
640 360
255
";
    assert!(ppm.starts_with(header));
    assert_eq!(ppm.len(), header.len() + 640 * 360 * 3);
    assert_eq!(
        (json["w"].as_u64(), json["h"].as_u64()),
        (Some(640), Some(360))
    );
    json
}

#[test]
#[ignore = "Requiere ffmpeg, ffprobe y testdata"]
fn timecode() {
    for (t, expected) in [(0., 0.), (10., 10.010), (61.5, 61.520), (119., 119.036)] {
        let j = frame("V_timecode", t);
        let pts = j["pts"].as_f64().unwrap();
        assert!(pts >= t && (pts - expected).abs() <= 0.001, "{j}");
        assert_eq!(j["hdr"], false);
    }
}
#[test]
#[ignore = "Requiere ffmpeg con zscale y tonemap"]
fn hdr10() {
    let j = frame("V_hdr10", 10.);
    assert_eq!(j["hdr"], true);
    assert_eq!(j["tonemapped"], true);
}
