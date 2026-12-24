//! Lectura selectiva del índice y de los bloques de una pista.
use crate::{
    decode::Progress,
    lang::say,
    subs::{Cue, Cues, clean},
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::Ordering::Relaxed,
};

pub fn vint(f: &mut impl Read, id: bool) -> Result<u64> {
    let mut b = [0; 8];
    f.read_exact(&mut b[..1])?;
    let n = b[0].leading_zeros() as usize;
    ensure!(n < 8, say!("Entero EBML inválido", "Invalid EBML integer"));
    if !id {
        b[0] ^= 128 >> n;
    }
    f.read_exact(&mut b[1..=n])?;
    let v = uint(&b[..=n])?;
    // Todo unos es un tamaño desconocido: con MAX, sumarlo a una posición siempre falla.
    Ok(if !id && v == (1 << (7 * (n + 1))) - 1 {
        u64::MAX
    } else {
        v
    })
}
pub fn uint(b: &[u8]) -> Result<u64> {
    ensure!(
        (1..=8).contains(&b.len()),
        say!("Longitud inválida", "Invalid length")
    );
    Ok(b.iter().fold(0, |v, x| v << 8 | *x as u64))
}
pub fn children(mut b: &[u8]) -> impl Iterator<Item = Result<(u64, &[u8])>> {
    std::iter::from_fn(move || {
        if b.is_empty() {
            return None;
        }
        let item = (|| {
            let id = vint(&mut b, true)?;
            let n = vint(&mut b, false)?;
            let (x, rest) = b
                .split_at_checked(n as usize)
                .with_context(|| say!("Elemento truncado", "Truncated element"))?;
            b = rest;
            Ok((id, x))
        })();
        if item.is_err() {
            b = &[]
        }
        Some(item)
    })
}
pub fn get(b: &[u8], id: u64) -> Result<&[u8]> {
    for item in children(b) {
        let (k, v) = item?;
        if k == id {
            return Ok(v);
        }
    }
    anyhow::bail!(say!("Falta elemento {id:x}", "Missing element {id:x}"))
}
pub fn num(b: &[u8], id: u64) -> Result<u64> {
    uint(get(b, id)?)
}
pub fn header(f: &mut (impl Read + Seek), pos: u64) -> Result<(u64, u64, u64)> {
    f.seek(SeekFrom::Start(pos))?;
    let id = vint(f, true)?;
    let size = vint(f, false)?;
    Ok((id, f.stream_position()?, size))
}
pub fn bytes(f: &mut impl Read, n: u64, max: u64) -> Result<Vec<u8>> {
    ensure!(
        n <= max,
        say!("Elemento demasiado grande", "Element too large")
    );
    let mut v = Vec::new();
    f.take(n).read_to_end(&mut v)?;
    ensure!(
        v.len() == n as usize,
        say!("Elemento truncado", "Truncated element")
    );
    Ok(v)
}
pub const CUES: u64 = 0x1c53bb6b;
pub const INFO: u64 = 0x1549a966;
pub const TRACKS: u64 = 0x1654ae6b;
pub const CLUSTER: u64 = 0x1f43b675;
pub fn metadata(
    f: &mut (impl Read + Seek),
) -> Result<(u64, std::collections::HashMap<u64, Vec<u8>>)> {
    let (id, p, n) = header(f, 0)?;
    ensure!(id == 0x1a45dfa3, say!("Falta cabecera", "Missing header"));
    let (id, base, _) = header(
        f,
        p.checked_add(n)
            .with_context(|| say!("Posición inválida", "Invalid position"))?,
    )?;
    ensure!(id == 0x18538067, say!("Falta segmento", "Missing segment"));
    let mut map = std::collections::HashMap::new();
    let mut pos = base;
    for _ in 0..128 {
        let (id, p, n) = header(f, pos)?;
        if id == CLUSTER {
            break;
        }
        if id == 0x114d9b74 {
            for item in children(&bytes(f, n, 1 << 20)?) {
                let (k, v) = item?;
                if k != 0x4dbb {
                    continue;
                }
                let key = num(v, 0x53ab)?;
                if matches!(key, INFO | TRACKS | CUES) && !map.contains_key(&key) {
                    let (actual, _, len) = header(
                        f,
                        base.checked_add(num(v, 0x53ac)?)
                            .with_context(|| say!("Posición inválida", "Invalid position"))?,
                    )?;
                    ensure!(actual == key, say!("Índice inválido", "Invalid index"));
                    map.insert(key, bytes(f, len, 64 << 20)?);
                }
            }
        } else if matches!(id, INFO | TRACKS | CUES) {
            map.insert(id, bytes(f, n, 64 << 20)?);
        }
        if map.len() == 3 {
            break;
        }
        pos = p
            .checked_add(n)
            .with_context(|| say!("Posición inválida", "Invalid position"))?;
    }
    Ok((base, map))
}
struct Entry {
    time: f64,
    duration: f64,
    cluster: u64,
    relative: u64,
}
struct Track<'a> {
    number: u64,
    codec: &'a str,
    compression: Option<(u64, &'a [u8])>,
}
impl Track<'_> {
    fn packet(&self, f: &mut File, e: &Entry) -> Result<Vec<u8>> {
        let (id, p, n) = header(f, e.cluster)?;
        ensure!(
            id == CLUSTER && e.relative < n,
            say!("Cluster inválido", "Invalid cluster")
        );
        let (id, _, size) = header(
            f,
            p.checked_add(e.relative)
                .with_context(|| say!("Posición inválida", "Invalid position"))?,
        )?;
        let buf = bytes(f, size, 8 << 20)?;
        let mut block = match id {
            0xa0 => get(&buf, 0xa1)?,
            0xa3 => buf.as_slice(),
            _ => anyhow::bail!(say!("Bloque inválido", "Invalid block")),
        };
        ensure!(
            vint(&mut block, false)? == self.number && block.len() >= 3 && block[2] & 6 == 0,
            say!(
                "Bloque de otra pista o agrupado",
                "Block from another track, or laced"
            )
        );
        let data = &block[3..];
        match self.compression {
            None => Ok(data.to_vec()),
            Some((3, h)) => Ok([h, data].concat()),
            Some((0, _)) => {
                let mut v = Vec::new();
                flate2::read::ZlibDecoder::new(data)
                    .take(8_388_609)
                    .read_to_end(&mut v)?;
                ensure!(
                    v.len() <= 8_388_608,
                    say!(
                        "Bloque descomprimido excesivo",
                        "Decompressed block too large"
                    )
                );
                Ok(v)
            }
            _ => anyhow::bail!(say!("Compresión desconocida", "Unknown compression")),
        }
    }
}
fn objects(mut b: &[u8]) -> Result<bool> {
    while b.len() >= 3 {
        let n = u16::from_be_bytes([b[1], b[2]]) as usize;
        let segment = b
            .get(3..3 + n)
            .with_context(|| say!("PGS truncado", "Truncated PGS"))?;
        if b[0] == 0x16 {
            return Ok(*segment
                .get(10)
                .with_context(|| say!("PCS truncado", "Truncated PCS"))?
                > 0);
        }
        b = &b[3 + n..];
    }
    Ok(false)
}
pub fn read(path: &Path, tid: usize, p: &Progress, on: &mut dyn FnMut(Cues)) -> Result<()> {
    let mut f = File::open(path)?;
    let (base, map) = metadata(&mut f)?;
    let scale = num(
        map.get(&INFO)
            .with_context(|| say!("Sin Info", "No Info"))?,
        0x2ad7b1,
    )
    .unwrap_or(1000000) as f64
        * 1e-9;
    let track = children(
        map.get(&TRACKS)
            .with_context(|| say!("Sin pistas", "No tracks"))?,
    )
    .filter_map(|x| match x {
        Ok((0xae, v)) => Some(v),
        _ => None,
    })
    .nth(tid)
    .with_context(|| say!("Pista inexistente", "No such track"))?;
    let codec = std::str::from_utf8(get(track, 0x86)?)?.trim_end_matches('\0');
    ensure!(
        codec.starts_with("S_"),
        say!("No es subtítulo", "Not a subtitle")
    );
    let compression = if let Ok(enc) = get(track, 0x6d80) {
        let c = get(get(enc, 0x6240)?, 0x5034)?;
        Some((
            num(c, 0x4254).unwrap_or(0),
            get(c, 0x4255).unwrap_or_default(),
        ))
    } else {
        None
    };
    ensure!(
        compression.is_none_or(|(_, h)| h.len() <= 65536),
        say!("Cabecera excesiva", "Header too large")
    );
    let t = Track {
        number: num(track, 0xd7)?,
        codec,
        compression,
    };
    ensure!(
        scale > 0.,
        say!("Escala de tiempo inválida", "Invalid time scale")
    );
    let mut entries = Vec::new();
    for item in children(
        map.get(&CUES)
            .with_context(|| say!("Sin índice", "No index"))?,
    ) {
        let (k, v) = item?;
        if k != 0xbb {
            continue;
        }
        for child in children(v) {
            let (id, x) = child?;
            if id != 0xb7 || num(x, 0xf7)? != t.number {
                continue;
            }
            ensure!(
                entries.len() < 300000,
                say!("Demasiados subtítulos", "Too many subtitles")
            );
            entries.push(Entry {
                time: num(v, 0xb3)? as f64 * scale,
                duration: num(x, 0xb2).unwrap_or(0) as f64 * scale,
                cluster: base
                    .checked_add(num(x, 0xf1)?)
                    .with_context(|| say!("Posición inválida", "Invalid position"))?,
                relative: num(x, 0xf0)?,
            });
        }
    }
    ensure!(
        !entries.is_empty(),
        say!("Sin entradas en el índice", "No entries in the index")
    );
    entries.sort_by(|a, b| a.time.total_cmp(&b.time));
    let image = matches!(codec, "S_HDMV/PGS" | "S_VOBSUB");
    let mut cues = Cues {
        image,
        ..Default::default()
    };
    for (i, e) in entries.iter().enumerate() {
        let next = entries.get(i + 1).map_or(e.time + 5., |x| x.time);
        let end = if codec == "S_HDMV/PGS" {
            next
        } else if e.duration > 0. {
            e.time + e.duration
        } else {
            next.min(e.time + 5.)
        };
        cues.list.push(Cue {
            start: e.time,
            end,
            text: String::new(),
        });
    }
    ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
    if !image {
        on(cues.clone())
    }
    if codec != "S_VOBSUB" {
        let total = std::sync::atomic::AtomicUsize::new(0);
        cues.list
            .par_chunks_mut(64)
            .zip(entries.par_chunks(64))
            .try_for_each(|(chunk, es)| -> Result<()> {
                let mut f = File::open(path)?;
                for (c, e) in chunk.iter_mut().zip(es) {
                    ensure!(!p.cancel.load(Relaxed), say!("Cancelado", "Cancelled"));
                    let data = t.packet(&mut f, e)?;
                    if image {
                        if !objects(&data)? {
                            c.end = c.start
                        }
                    } else {
                        let s = std::str::from_utf8(&data)?;
                        let text = match t.codec {
                            "S_TEXT/ASS" | "S_TEXT/SSA" => s
                                .splitn(9, ',')
                                .nth(8)
                                .with_context(|| say!("ASS incompleto", "Incomplete ASS"))?,
                            _ => s,
                        };
                        c.text = clean(text);
                        ensure!(
                            total.fetch_add(c.text.len(), Relaxed) < 64 << 20,
                            say!("Texto excesivo", "Too much text")
                        );
                    }
                }
                Ok(())
            })?;
    }
    cues.list.retain(|c| c.end > c.start);
    ensure!(
        !cues.list.is_empty(),
        say!("Sin subtítulos visibles", "No visible subtitles")
    );
    on(cues);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncados() {
        for b in [&[0][..], &[0xae, 0xff, 1], &[1, 2]] {
            assert!(children(b).next().unwrap().is_err())
        }
        assert!(objects(&[0x16, 0, 12, 1]).is_err());
    }
}
