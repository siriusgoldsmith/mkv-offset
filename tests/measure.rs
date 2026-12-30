use serde_json::Value;
use std::process::Command;
#[test]
#[ignore = "Requiere ffmpeg, ffprobe y testdata"]
fn measure_examples() {
    for (name, index, expected) in [
        ("B1_plus2500", "0", [2500.; 3]),
        ("B2_minus800", "0", [-800.; 3]),
        ("B3_start500", "0", [-500.; 3]),
        ("B4_pal_drift", "0", [928.8, 5843.9, 10758.9]),
        ("C_dts_plus1000", "0", [989.33; 3]),
        ("C_truehd_minus250", "0", [-250.; 3]),
        ("A", "1", [0.; 3]),
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_mkv-offset"));
        cmd.args([
            "measure",
            "testdata/A.mkv",
            "0",
            &format!("testdata/{name}.mkv"),
            index,
            "--at",
            "30",
            "--at",
            "150",
            "--at",
            "270",
        ]);
        let pal = name == "B4_pal_drift";
        if pal {
            cmd.args(["--range", "15"]);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        println!("{name} {}", String::from_utf8_lossy(&out.stdout));
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(data["decode_s"].as_f64().unwrap() > 0.);
        let points = data["points"].as_array().unwrap();
        assert_eq!(points.len(), 3);
        for (p, target) in points.iter().zip(expected) {
            assert!(
                (p["offset_ms"].as_f64().unwrap() - target).abs() <= 2.,
                "{name} {p}"
            );
        }
        if pal {
            let fit = &data["drift"];
            assert_eq!(fit["suggested_ratio"], "25/23.976");
            assert!((fit["r"].as_f64().unwrap() - 25025. / 24000.).abs() < 1e-5);
            assert!((fit["d_ms"].as_f64().unwrap() + 312.81).abs() < 2.);
        }
    }
}
/// El ffmpeg incluido se saca y funciona sin ninguno en el PATH.
#[test]
#[ignore = "Requiere testdata"]
#[cfg(all(target_os = "linux", feature = "portable"))]
fn measure_portable() {
    let data = std::env::temp_dir().join(format!("mkv-offset-portable-{}", std::process::id()));
    let out = Command::new(env!("CARGO_BIN_EXE_mkv-offset"))
        .args(["measure", "testdata/A.mkv", "0"])
        .args(["testdata/B1_plus2500.mkv", "0", "--at", "60"])
        .env("XDG_DATA_HOME", &data)
        .env("PATH", "")
        .output();
    let made = data.join("mkv-offset").read_dir().map(|d| d.count());
    std::fs::remove_dir_all(&data).unwrap();
    let out = out.unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{error}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let offset = v["points"][0]["offset_ms"].as_f64().unwrap();
    assert!((offset - 2500.).abs() <= 2., "{v}");
    // La carpeta y su bloqueo.
    assert_eq!(made.unwrap(), 2);
}
/// Misma música y efectos, voces distintas: 5.1, estéreo y cruzado.
#[test]
#[ignore = "Requiere ffmpeg, ffprobe y testdata (generate_dubs.sh)"]
fn measure_dubs() {
    let run = |b: &str, i: &str, j: &str| -> Vec<Value> {
        let out = Command::new(env!("CARGO_BIN_EXE_mkv-offset"))
            .args(["measure", "testdata/E_original.mkv", i, b, j])
            .args(["--at", "35", "--at", "60", "--at", "85"])
            .args(["--window", "40", "--range", "8"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        println!("{b} {i} {j} {}", String::from_utf8_lossy(&out.stdout));
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        data["points"].as_array().unwrap().clone()
    };
    for (i, j) in [("0", "0"), ("1", "1"), ("0", "1"), ("1", "0")] {
        let points = run("testdata/E_doblaje_minus1350.mkv", i, j);
        assert_eq!(points.len(), 3);
        for p in points {
            assert!(
                (p["offset_ms"].as_f64().unwrap() + 1350.).abs() <= 2.,
                "{p}"
            );
            assert!(p["confidence"].as_f64().unwrap() >= 0.5, "{p}");
        }
    }
    // Otra película: nada debe parecer fiable.
    for p in run("testdata/A.mkv", "0", "0") {
        assert!(p["confidence"].as_f64().unwrap() < 0.12, "{p}");
    }
}
