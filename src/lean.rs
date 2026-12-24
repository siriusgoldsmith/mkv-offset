//! Vía rápida: lee del MKV solo los bloques de una pista de audio y arma con ellos un
//! Matroska mínimo para la entrada estándar de ffmpeg. Ante cualquier duda devuelve un
//! error y quien llama repite el tramo con ffmpeg sobre el archivo.
use crate::{
    lang::say,
    mkv::{CLUSTER, CUES, INFO, TRACKS, bytes, children, get, header, metadata, num, uint, vint},
    probe::Track,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

pub mod bench;
#[cfg(test)]
pub mod tests;

/// Red simulada para medir: espera por lectura y ancho de banda común a todos los hilos.
pub struct Net {
    pub latency: Duration,
    pub rate: f64,
    pub free: Mutex<Instant>,
}
#[derive(Default)]
pub struct Stats {
    pub reads: AtomicU64,
    pub bytes: AtomicU64,
    pub net: Option<Net>,
}
#[derive(Clone)]
pub struct Tune {
    /// Bytes por lectura. Un salto mayor que lo que queda en el búfer cuesta otra lectura.
    pub chunk: usize,
    /// Clústeres leídos a la vez: solapa las esperas de red, que en serie serían una por fotograma.
    pub lanes: usize,
    pub stats: Arc<Stats>,
}
impl Default for Tune {
    fn default() -> Self {
        Self {
            // Medidos con 0, 0,5 y 2 ms por lectura (ver SPEC.md).
            chunk: 32 << 10,
            lanes: 8,
            stats: Default::default(),
        }
    }
}

struct Reader {
    file: File,
    buf: Vec<u8>,
    at: u64,
    pos: u64,
    tune: Tune,
}
impl Reader {
    fn open(path: &Path, tune: &Tune) -> Result<Self> {
        Ok(Self {
            file: File::open(path)?,
            buf: Vec::new(),
            at: 0,
            pos: 0,
            tune: tune.clone(),
        })
    }
    fn left(&self) -> &[u8] {
        self.pos
            .checked_sub(self.at)
            .and_then(|i| self.buf.get(i as usize..))
            .unwrap_or_default()
    }
}
impl Read for Reader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.left().is_empty() {
            self.at = self.pos;
            self.file.seek(SeekFrom::Start(self.pos))?;
            self.buf.resize(self.tune.chunk.max(out.len()), 0);
            let n = self.file.read(&mut self.buf);
            self.buf.truncate(*n.as_ref().unwrap_or(&0));
            n?;
            let s = &self.tune.stats;
            s.reads.fetch_add(1, Relaxed);
            s.bytes.fetch_add(self.buf.len() as u64, Relaxed);
            if let Some(net) = &s.net {
                let ready = {
                    let mut free = net.free.lock().unwrap();
                    let busy = Duration::from_secs_f64(self.buf.len() as f64 / net.rate);
                    *free = (*free).max(Instant::now()) + busy;
                    *free + net.latency
                };
                thread::sleep(ready.saturating_duration_since(Instant::now()));
            }
        }
        let n = self.left().len().min(out.len());
        out[..n].copy_from_slice(&self.left()[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}
impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.pos = match to {
            SeekFrom::Start(n) => n,
            SeekFrom::Current(n) => self.pos.saturating_add_signed(n),
            SeekFrom::End(_) => return Err(std::io::ErrorKind::Unsupported.into()),
        };
        Ok(self.pos)
    }
}

fn element(out: &mut Vec<u8>, id: u64, data: &[u8]) {
    let b = id.to_be_bytes();
    out.extend(&b[id.leading_zeros() as usize / 8..]);
    out.extend((data.len() as u64 | 1 << 56).to_be_bytes());
    out.extend(data);
}

/// Lo que aporta un clúster: su copia sin otras pistas y los tiempos que contiene.
#[derive(Default)]
struct Part {
    data: Vec<u8>,
    first: Option<f64>,
    past: bool,
}
struct Range {
    number: u64,
    scale: f64,
    until: f64,
}
impl Range {
    fn read(&self, r: &mut Reader, p: u64, n: u64, stop: &AtomicBool) -> Result<Part> {
        let end = p + n;
        let (mut pos, mut time) = (p, None);
        let mut part = Part::default();
        let mut body = Vec::new();
        while pos < end {
            ensure!(!stop.load(Relaxed), say!("Cancelado", "Cancelled"));
            let (id, q, size) = header(r, pos)?;
            let next = q
                .checked_add(size)
                .filter(|&x| x <= end)
                .with_context(|| say!("Bloque truncado", "Truncated block"))?;
            match id {
                0xe7 => {
                    let raw = bytes(r, size, 8)?;
                    time = Some(uint(&raw)?);
                    element(&mut body, id, &raw);
                }
                0xa3 | 0xa0 => {
                    let (mut kind, mut at, mut after) = (id, q, q);
                    // Un BlockGroup puede llevar otros elementos antes del bloque.
                    while !matches!(kind, 0xa1 | 0xa3) {
                        ensure!(
                            after < next,
                            say!("Grupo sin bloque", "Group without a block")
                        );
                        let n;
                        (kind, at, n) = header(r, after)?;
                        after = at
                            .checked_add(n)
                            .with_context(|| say!("Grupo truncado", "Truncated group"))?;
                    }
                    r.seek(SeekFrom::Start(at))?;
                    if vint(r, false)? == self.number {
                        let mut rel = [0; 2];
                        r.read_exact(&mut rel)?;
                        let base = time.with_context(|| {
                            say!(
                                "Bloque sin tiempo de clúster",
                                "Block without a cluster time"
                            )
                        })?;
                        let t = (base as f64 + i16::from_be_bytes(rel) as f64) * self.scale;
                        if t > self.until {
                            part.past = true;
                            break;
                        }
                        part.first.get_or_insert(t);
                        r.seek(SeekFrom::Start(pos))?;
                        body.extend(bytes(r, next - pos, 16 << 20)?);
                        ensure!(
                            body.len() <= 256 << 20,
                            say!("Clúster excesivo", "Cluster too large")
                        );
                    }
                }
                // Void, CRC-32, Position, PrevSize y SilentTracks.
                0xec | 0xbf | 0xa7 | 0xab | 0x5854 => {}
                _ => anyhow::bail!(say!(
                    "Elemento {id:x} inesperado",
                    "Unexpected element {id:x}"
                )),
            }
            pos = next;
        }
        if part.first.is_some() {
            element(&mut part.data, CLUSTER, &body);
        }
        Ok(part)
    }
}

/// Códecs comprobados con las pruebas. El origen de muestras de `aligned` depende de ellos.
pub fn codec(t: &Track) -> Option<&'static str> {
    Some(match t.codec.as_str() {
        "ac3" => "A_AC3",
        "eac3" => "A_EAC3",
        "dts" => "A_DTS",
        "truehd" => "A_TRUEHD",
        "aac" => "A_AAC",
        "flac" => "A_FLAC",
        _ => return None,
    })
}
pub struct Feed {
    path: PathBuf,
    r: Reader,
    head: Vec<u8>,
    range: Range,
    pos: u64,
    len: u64,
    /// El primer bloque debe llegar antes de este tiempo, o faltaría audio al principio.
    latest: f64,
}
impl Feed {
    /// `seek` es el instante desde el que hace falta audio; None empieza por el primer clúster.
    pub fn open(
        path: &Path,
        t: &Track,
        seek: Option<f64>,
        until: f64,
        tune: &Tune,
    ) -> Result<Self> {
        let name = codec(t).with_context(|| say!("Códec no comprobado", "Untested codec"))?;
        let mut r = Reader::open(path, tune)?;
        let len = r.file.metadata()?.len();
        let (id, p, n) = header(&mut r, 0)?;
        ensure!(
            id == 0x1a45dfa3 && n < 4096,
            say!("Falta cabecera", "Missing header")
        );
        r.seek(SeekFrom::Start(0))?;
        let mut head = bytes(&mut r, p + n, 8192)?;
        let (base, map) = metadata(&mut r)?;
        let info = map
            .get(&INFO)
            .with_context(|| say!("Sin Info", "No Info"))?;
        let scale = num(info, 0x2ad7b1).unwrap_or(1_000_000) as f64 * 1e-9;
        ensure!(
            scale > 0.,
            say!("Escala de tiempo inválida", "Invalid time scale")
        );
        let entry = children(
            map.get(&TRACKS)
                .with_context(|| say!("Sin pistas", "No tracks"))?,
        )
        .filter_map(|x| match x {
            Ok((0xae, v)) => Some(v),
            _ => None,
        })
        .nth(t.tid)
        .with_context(|| say!("Pista inexistente", "No such track"))?;
        let codec = std::str::from_utf8(get(entry, 0x86)?)?.trim_end_matches('\0');
        ensure!(
            num(entry, 0x83)? == 2 && codec.split('/').next() == Some(name),
            say!(
                "La pista no coincide con la de ffprobe",
                "The track does not match the one from ffprobe"
            )
        );
        // Segment de tamaño desconocido: ffmpeg lee hasta que se cierre la tubería.
        head.extend([0x18, 0x53, 0x80, 0x67, 1, 255, 255, 255, 255, 255, 255, 255]);
        element(&mut head, INFO, info);
        let mut tracks = Vec::new();
        element(&mut tracks, 0xae, entry);
        element(&mut head, TRACKS, &tracks);

        // Los Cues suelen indexar solo el video. Sirven igual: dan el inicio del clúster.
        let mut pos = None;
        for item in children(
            map.get(&CUES)
                .with_context(|| say!("Sin índice", "No index"))?,
        ) {
            let (k, v) = item?;
            if k != 0xbb {
                continue;
            }
            let time = num(v, 0xb3)? as f64 * scale;
            let cluster = base
                .checked_add(num(get(v, 0xb7)?, 0xf1)?)
                .with_context(|| say!("Posición inválida", "Invalid position"))?;
            if seek.is_some_and(|s| time <= s - 0.2) && pos.is_none_or(|(t, _)| time >= t) {
                pos = Some((time, cluster));
            }
        }
        let pos = if let Some((_, pos)) = pos {
            pos
        } else {
            let mut pos = base;
            for _ in 0..128 {
                let (id, p, n) = header(&mut r, pos)?;
                if id == CLUSTER {
                    break;
                }
                pos = p
                    .checked_add(n)
                    .with_context(|| say!("Posición inválida", "Invalid position"))?;
            }
            pos
        };
        ensure!(
            header(&mut r, pos)?.0 == CLUSTER,
            say!("Índice inválido", "Invalid index")
        );
        Ok(Self {
            path: path.into(),
            r,
            head,
            range: Range {
                number: num(entry, 0xd7)?,
                scale,
                until,
            },
            pos,
            len,
            latest: seek.map_or(f64::INFINITY, |s| s + 0.75),
        })
    }
    /// Devuelve si llegó al final del archivo. Que ffmpeg cierre la tubería no es un error.
    pub fn run(mut self, mut out: impl Write, stop: &AtomicBool) -> Result<bool> {
        if out.write_all(&self.head).is_err() {
            return Ok(false);
        }
        let result = thread::scope(|s| {
            let result = self.clusters(&mut out, stop, s);
            // Los hilos adelantados no tienen a quién entregar: que no sigan leyendo.
            if !matches!(result, Ok(true)) {
                stop.store(true, Relaxed);
            }
            result
        });
        drop(out);
        result
    }
    fn clusters<'s, 'e>(
        &'e mut self,
        out: &mut impl Write,
        stop: &'e AtomicBool,
        s: &'s thread::Scope<'s, 'e>,
    ) -> Result<bool> {
        let (mut pos, len, mut latest) = (self.pos, self.len, Some(self.latest));
        let (path, r, range) = (&self.path, &mut self.r, &self.range);
        let mut queue = VecDeque::new();
        let mut idle: Vec<Reader> = Vec::new();
        let mut end = None;
        loop {
            while end.is_none() && queue.len() < r.tune.lanes {
                if pos == len {
                    end = Some(Ok(true));
                    break;
                }
                let step = (|| -> Result<Option<u64>> {
                    let (id, p, n) = header(r, pos)?;
                    let next = p.checked_add(n).filter(|&x| x <= len).with_context(|| {
                        say!(
                            "Clúster truncado o de tamaño desconocido",
                            "Truncated cluster or unknown size"
                        )
                    })?;
                    if id == CLUSTER {
                        let (k, _, size) = header(r, p)?;
                        // Pasado el final solo se avanza de uno en uno, por si el audio va retrasado.
                        if k == 0xe7
                            && !queue.is_empty()
                            && uint(&bytes(r, size, 8)?)? as f64 * range.scale > range.until
                        {
                            return Ok(None);
                        }
                        let mut own = idle.pop().map_or_else(|| Reader::open(path, &r.tune), Ok)?;
                        r.seek(SeekFrom::Start(pos))?;
                        own.at = pos;
                        own.buf = r.left().to_vec();
                        queue.push_back(s.spawn(move || {
                            let part = range.read(&mut own, p, n, stop);
                            (own, part)
                        }));
                    } else {
                        ensure!(
                            matches!(
                                id,
                                CUES | INFO
                                    | TRACKS
                                    | 0x114d9b74
                                    | 0x1254c367
                                    | 0x1043a770
                                    | 0x1941a469
                                    | 0xec
                                    | 0xbf
                            ),
                            say!("Elemento {id:x} inesperado", "Unexpected element {id:x}")
                        );
                    }
                    Ok(Some(next))
                })();
                match step {
                    Ok(Some(next)) => pos = next,
                    Ok(None) => break,
                    // Primero se entrega lo ya leído; el error corta después.
                    Err(e) => end = Some(Err(e)),
                }
            }
            let Some(job) = queue.pop_front() else {
                return end.unwrap_or(Ok(true));
            };
            let (own, part) = job
                .join()
                .ok()
                .with_context(|| say!("Falló un hilo de lectura", "A reading thread failed"))?;
            if stop.load(Relaxed) {
                return Ok(false);
            }
            let part = part?;
            idle.push(own);
            if let Some(t) = part.first
                && let Some(latest) = latest.take()
            {
                ensure!(
                    t <= latest,
                    say!(
                        "El audio empieza tarde en el clúster",
                        "The audio starts late in the cluster"
                    )
                );
            }
            if out.write_all(&part.data).is_err() || part.past {
                return Ok(false);
            }
        }
    }
}
