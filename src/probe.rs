use crate::lang::say;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{path::Path, process::Command};

#[derive(Clone, Default, Debug)]
pub struct Track {
    pub padding: usize,
    pub end: Option<f64>,
    pub tid: usize,
    pub index: usize,
    pub start: f64,
    pub default: bool,
    pub codec: String,
    pub profile: String,
    pub channels: u64,
    pub layout: String,
    pub rate: String,
    pub language: String,
    pub title: String,
}
/// Pista de subtítulos. `index` es el orden entre los subtítulos del archivo.
#[derive(Clone, Default, Debug)]
pub struct Sub {
    pub tid: usize,
    pub index: usize,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub default: bool,
    pub forced: bool,
    pub count: Option<usize>,
}
impl Sub {
    /// PGS, VobSub y DVB son imágenes: solo tienen tiempos, no texto.
    pub fn image(&self) -> bool {
        matches!(
            self.codec.as_str(),
            "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub"
        )
    }
}
#[derive(Default)]
pub struct Info {
    pub subs: Vec<Sub>,
    pub video: Option<Video>,
    pub duration: f64,
    pub tracks: Vec<Track>,
}
#[derive(Clone, Debug)]
pub struct Video {
    pub index: usize,
    pub ordinal: usize,
    pub codec: String,
    pub width: u64,
    pub height: u64,
    pub sample_aspect_ratio: (u32, u32),
    pub r_frame_rate: (u32, u32),
    pub color_transfer: String,
    pub start_time: f64,
}
impl Video {
    pub fn fps(&self) -> f64 {
        self.r_frame_rate.0 as f64 / self.r_frame_rate.1 as f64
    }
}
fn fraction(s: &str) -> Option<(u32, u32)> {
    let (a, b) = s.split_once(['/', ':'])?;
    Some((a.parse().ok()?, b.parse().ok()?)).filter(|&(a, b)| a > 0 && b > 0)
}
/// Ruta de una herramienta externa (ffmpeg, ffprobe): primero junto a este ejecutable
/// (uso portable), si no, se busca en el PATH.
pub fn tool(name: &str) -> std::path::PathBuf {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&file)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| file.into())
}
pub fn command(name: &str) -> Command {
    let mut c = Command::new(tool(name));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000);
    }
    c
}
pub fn probe(path: &Path) -> Result<Info> {
    let out = command("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-i",
        ])
        .arg(path)
        .output()
        .with_context(|| {
            say!(
                "No se pudo iniciar ffprobe. Ponlo junto a mkv-offset.exe o en el PATH",
                "Could not start ffprobe. Put it next to mkv-offset.exe or in the PATH"
            )
        })?;
    ensure!(
        out.status.success(),
        "ffprobe: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse(&out.stdout)
}
fn parse(bytes: &[u8]) -> Result<Info> {
    let v: Value = serde_json::from_slice(bytes)?;
    let mut tracks = vec![];
    let mut subs: Vec<Sub> = vec![];
    let mut video = None;
    let mut ordinal = 0;
    for s in v["streams"]
        .as_array()
        .with_context(|| say!("Sin streams", "No streams"))?
    {
        if s["codec_type"] == "video" {
            let field = |k: &str| s[k].as_str().unwrap_or_default();
            if video.is_none() && s["disposition"]["attached_pic"] == 0 {
                video = Some(Video {
                    ordinal,
                    index: s["index"].as_u64().unwrap_or_default() as usize,
                    codec: field("codec_name").into(),
                    width: s["width"].as_u64().unwrap_or_default(),
                    height: s["height"].as_u64().unwrap_or_default(),
                    sample_aspect_ratio: fraction(field("sample_aspect_ratio")).unwrap_or((1, 1)),
                    r_frame_rate: fraction(field("r_frame_rate")).unwrap_or((0, 1)),
                    color_transfer: field("color_transfer").into(),
                    start_time: field("start_time").parse().unwrap_or_default(),
                });
            }
            ordinal += 1;
        }
        if s["codec_type"] == "subtitle" {
            let tag = |k: &str| s["tags"][k].as_str().unwrap_or_default().to_owned();
            subs.push(Sub {
                tid: s["index"]
                    .as_u64()
                    .with_context(|| say!("Falta índice", "Missing index"))?
                    as usize,
                index: subs.len(),
                codec: s["codec_name"].as_str().unwrap_or_default().into(),
                language: s["tags"]["language"].as_str().unwrap_or("und").into(),
                title: tag("title"),
                default: s["disposition"]["default"] == 1,
                forced: s["disposition"]["forced"] == 1,
                count: tag("NUMBER_OF_FRAMES").parse().ok(),
            });
            continue;
        }
        if s["codec_type"] != "audio" {
            continue;
        }
        let field = |k: &str| s[k].as_str().unwrap_or_default().to_owned();
        tracks.push(Track {
            padding: s["initial_padding"].as_u64().unwrap_or(0) as usize,
            end: s["tags"]["DURATION"].as_str().and_then(|v| {
                v.split(':')
                    .try_fold(0., |n, x| Some(n * 60. + x.parse::<f64>().ok()?))
            }),
            tid: s["index"]
                .as_u64()
                .with_context(|| say!("Falta índice", "Missing index"))? as usize,
            index: tracks.len(),
            start: field("start_time").parse().unwrap_or(0.),
            default: s["disposition"]["default"] == 1,
            codec: field("codec_name"),
            profile: field("profile"),
            channels: s["channels"].as_u64().unwrap_or(0),
            layout: field("channel_layout"),
            rate: field("sample_rate"),
            language: s["tags"]["language"].as_str().unwrap_or("und").into(),
            title: s["tags"]["title"].as_str().unwrap_or_default().into(),
        });
    }
    ensure!(
        video.is_some() || !tracks.is_empty() || !subs.is_empty(),
        say!(
            "El archivo no tiene audio ni subtítulos",
            "The file has no audio or subtitles"
        )
    );
    Ok(Info {
        subs,
        video,
        duration: v["format"]["duration"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .unwrap_or_default(),
        tracks,
    })
}
#[test]
fn streams() {
    let i=parse(br#"{"format":{"duration":"12"},"streams":[{"codec_type":"video"},{"index":2,"codec_type":"audio","start_time":"-0.005","tags":{"language":"spa"}},{"index":4,"codec_type":"audio","disposition":{"default":1}}]}"#).unwrap();
    assert_eq!(i.duration, 12.);
    assert_eq!(i.tracks[0].start, -0.005);
    assert_eq!(i.tracks[0].language, "spa");
    assert_eq!((i.tracks[1].tid, i.tracks[1].index), (4, 1));
    assert!(i.tracks[1].default);
}

#[test]
fn subtitles() {
    let i=parse(br#"{"format":{},"streams":[{"index":0,"codec_type":"audio"},{"index":3,"codec_type":"subtitle","codec_name":"subrip","disposition":{"forced":1},"tags":{"language":"spa","title":"Latino","NUMBER_OF_FRAMES":"14"}},{"index":4,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle"}]}"#).unwrap();
    let s = &i.subs;
    assert_eq!((s[0].tid, s[0].index, s[1].tid, s[1].index), (3, 0, 4, 1));
    assert_eq!(
        (s[0].language.as_str(), s[0].title.as_str(), s[0].count),
        ("spa", "Latino", Some(14))
    );
    assert!(s[0].forced && !s[0].image() && s[1].image());
}

#[test]
fn skip_cover() {
    let v=parse(br#"{"streams":[{"codec_type":"video","disposition":{"attached_pic":1}},{"codec_type":"audio","index":1},{"codec_type":"video","index":2,"codec_name":"hevc","width":720,"height":576,"sample_aspect_ratio":"16:15","r_frame_rate":"24000/1001","start_time":"0.5","color_transfer":"smpte2084","disposition":{"attached_pic":0}}]}"#).unwrap().video.unwrap();
    assert_eq!((v.ordinal, v.index, v.width, v.height), (1, 2, 720, 576));
    assert_eq!(
        (v.sample_aspect_ratio, v.r_frame_rate),
        ((16, 15), (24000, 1001))
    );
    assert_eq!(v.start_time, 0.5);
    assert_eq!(v.color_transfer, "smpte2084");
    assert_eq!(v.codec, "hevc");
}
