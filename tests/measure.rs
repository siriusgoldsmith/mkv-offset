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
