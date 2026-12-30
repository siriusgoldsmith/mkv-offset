use crate::{
    decode,
    lang::{Say, say},
    lean::{self, Feed},
    probe::{self, Track, Video},
    video::{self, Frame},
};
use anyhow::{Context, Result, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

struct Process(Mutex<Child>);
impl Process {
    fn success(&self) -> bool {
        loop {
            match self.0.lock().unwrap().try_wait() {
                Ok(Some(status)) => return status.success(),
                Err(_) => return false,
                _ => {}
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}
struct Guard(Arc<Process>);
impl Drop for Guard {
    fn drop(&mut self) {
        let mut child = self.0.0.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}
fn spawn(cmd: &mut Command) -> Result<(Guard, ChildStdout, std::process::ChildStderr)> {
    // CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000 | 0x20);
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| crate::tools::failed("ffmpeg", e))?;
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    Ok((Guard(Arc::new(Process(Mutex::new(child)))), out, err))
}
type Stereo = [f32; 2];
#[derive(Default)]
struct Queue {
    samples: VecDeque<Stereo>,
    silence: usize,
    done: bool,
    error: Option<Say>,
}
impl Queue {
    fn available(&self) -> usize {
        if self.done {
            usize::MAX
        } else {
            self.silence + self.samples.len()
        }
    }
    fn next(&mut self) -> Stereo {
        if self.silence > 0 {
            self.silence -= 1;
            [0.; 2]
        } else {
            self.samples.pop_front().unwrap_or_default()
        }
    }
}
type Shared = Arc<Mutex<Queue>>;
/// Un ffmpeg de audio. Con `feeder`, lee los bloques que le manda `lean`.
struct Source {
    guard: Guard,
    out: ChildStdout,
    log: thread::JoinHandle<String>,
    feeder: Option<(thread::JoinHandle<Result<bool>>, Arc<AtomicBool>)>,
}
fn source(path: &Path, t: &Track, pos: usize, rate: usize, fast: bool) -> Result<Source> {
    let index = if fast { 0 } else { t.index };
    let mut cmd = decode::aligned((!fast).then_some(path), t, pos, rate, None, "");
    cmd.args([
        "-map",
        &format!("0:a:{index}"),
        "-vn",
        "-sn",
        "-dn",
        "-ac",
        "2",
        "-ar",
        &rate.to_string(),
        "-f",
        "f32le",
        "pipe:1",
    ]);
    if fast {
        cmd.stdin(Stdio::piped());
    }
    let (guard, out, mut err) = spawn(&mut cmd)?;
    let log = thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let pipe = guard.0.0.lock().unwrap().stdin.take();
    let feeder = pipe.map(|pipe| {
        let (path, t, stop) = (path.to_owned(), t.clone(), Arc::new(AtomicBool::new(false)));
        let flag = stop.clone();
        // El índice también se lee aquí: esta función se llama desde el hilo de la interfaz.
        let job = thread::spawn(move || {
            let seek = decode::seek(&t, pos, rate).1;
            Feed::open(&path, &t, seek, f64::INFINITY, &Default::default())?.run(pipe, &flag)
        });
        (job, stop)
    });
    Ok(Source {
        guard,
        out,
        log,
        feeder,
    })
}
fn audio(path: &Path, t: &Track, start: f64, rate: usize) -> Result<(Option<Guard>, Shared)> {
    stream(path, t, start, rate, Default::default())
}
/// `slow` cuenta las vueltas atrás, para que las pruebas las vean.
fn stream(
    path: &Path,
    t: &Track,
    start: f64,
    rate: usize,
    slow: Arc<AtomicUsize>,
) -> Result<(Option<Guard>, Shared)> {
    let pos = ((start - t.start) * rate as f64).round();
    let q = Arc::new(Mutex::new(Queue {
        silence: (-pos) as usize,
        done: t.end.is_some_and(|end| start >= end),
        ..Default::default()
    }));
    if q.lock().unwrap().done {
        return Ok((None, q));
    }
    let fast = lean::codec(t).is_some();
    slow.store(usize::from(!fast), Relaxed);
    let mut pos = pos.max(0.) as usize;
    let mut src = source(path, t, pos, rate, fast)?;
    let guard = Guard(src.guard.0.clone());
    let weak = Arc::downgrade(&q);
    let (path, t) = (path.to_owned(), t.clone());
    thread::spawn(move || {
        let first = pos;
        let mut bytes = [0; 8192];
        // `src` lleva su propio Guard: al salir de este hilo no queda ffmpeg, aunque el
        // Guard de quien llama se soltara justo durante el relevo.
        let error =
            loop {
                loop {
                    let Some(queue) = weak.upgrade() else { return };
                    if Arc::strong_count(&src.guard.0) == 1 {
                        return;
                    }
                    if queue.lock().unwrap().samples.len() >= rate {
                        drop(queue);
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    let n = match src.out.read(&mut bytes[..8185]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let end = n.next_multiple_of(8);
                    if src.out.read_exact(&mut bytes[n..end]).is_err() {
                        break;
                    }
                    pos += end / 8;
                    queue.lock().unwrap().samples.extend(
                        bytes[..end].as_chunks::<8>().0.iter().map(|b| {
                            [
                                f32::from_le_bytes(b[..4].try_into().unwrap()),
                                f32::from_le_bytes(b[4..].try_into().unwrap()),
                            ]
                        }),
                    );
                }
                let ok = src.guard.0.success();
                let Some((feeder, stop)) = src.feeder.take() else {
                    let msg = src.log.join().unwrap_or_default();
                    break (!ok).then(|| Say::of(|| format!("ffmpeg audio: {msg}")));
                };
                stop.store(true, Relaxed);
                let eof = matches!(feeder.join(), Ok(Ok(true)));
                let short = pos == first
                    || t.end
                        .is_some_and(|end| (pos as f64) < (end - t.start - 0.1) * rate as f64);
                if ok && eof && !short {
                    break None;
                }
                if Arc::strong_count(&src.guard.0) == 1 {
                    return;
                }
                // Sigue el método actual desde la primera muestra que falta.
                slow.fetch_add(1, Relaxed);
                match source(&path, &t, pos, rate, false) {
                    Ok(next) => {
                        // Mismo Process: el Guard de quien llama pasa a cerrar el ffmpeg nuevo.
                        std::mem::swap(
                            &mut *src.guard.0.0.lock().unwrap(),
                            &mut *next.guard.0.0.lock().unwrap(),
                        );
                        (src.out, src.log) = (next.out, next.log);
                    }
                    Err(e) => break Some(Say::of(|| format!("{e}"))),
                }
            };
        if let Some(queue) = weak.upgrade() {
            let mut q = queue.lock().unwrap();
            q.done = true;
            q.error = error;
        }
    });
    Ok((Some(guard), q))
}

// Audio ya decodificado de un intervalo. Los índices cuentan muestras del dispositivo
// desde el cero del archivo. Fuera de `data` suena silencio.
#[derive(Default)]
struct Tape {
    from: i64,
    to: i64,
    data: Vec<Stereo>,
}
impl Tape {
    fn covers(&self, lo: i64, hi: i64) -> bool {
        self.from <= lo && hi <= self.to
    }
    fn at(&self, i: i64) -> Stereo {
        usize::try_from(i - self.from)
            .ok()
            .and_then(|i| self.data.get(i).copied())
            .unwrap_or_default()
    }
}
fn blend(a: Stereo, b: Stereo, k: f32) -> Stereo {
    [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
}
// Tramo que se repite. `from` es la muestra de cada archivo donde empieza la vuelta:
// mover B solo cambia from[1], así que ni A ni el cabezal se enteran.
struct Repeat {
    tapes: [Tape; 2],
    from: [i64; 2],
    old: [i64; 2],
    fade: usize,
    len: usize,
    phase: usize,
    ramp: usize,
    waiting: bool,
}
impl Repeat {
    fn missing(&self, i: usize) -> bool {
        !self.tapes[i].covers(self.from[i], self.from[i] + self.len as i64)
    }
    fn aim(&mut self, from: [i64; 2], len: usize) {
        if from != self.from {
            // A mitad de un fundido anterior se parte de lo que más suena.
            if self.fade < self.ramp / 2 {
                self.old = self.from;
            }
            self.from = from;
            self.fade = self.ramp;
        }
        self.len = len.max(1);
        self.phase %= self.len;
    }
    fn next(&mut self) -> [Stereo; 2] {
        let p = self.phase as i64;
        let k = self.fade as f32 / self.ramp as f32;
        // Un fundido de pocos ms en la costura y al mover B evita los chasquidos.
        let edge = self.phase.min(self.len - 1 - self.phase) as f32 / self.ramp as f32;
        let out = [0, 1].map(|i| {
            let new = self.tapes[i].at(self.from[i] + p);
            let v = if self.fade > 0 {
                blend(new, self.tapes[i].at(self.old[i] + p), k)
            } else {
                new
            };
            v.map(|x| x * edge.min(1.))
        });
        self.fade = self.fade.saturating_sub(1);
        self.phase = (self.phase + 1) % self.len;
        out
    }
}

struct Mixer {
    repeat: Option<Repeat>,
    lanes: [Shared; 2],
    rate: usize,
    mode: usize,
    volume: f32,
    loading: bool,
    consumed: u64,
    heard: u64,
    suspended: bool,
    // Mapa entre tramas del dispositivo (incluido silencio por espera) y contenido.
    output: u64,
    history: VecDeque<(u64, u64, bool)>,
    /// Un aviso del que el sonido suele recuperarse solo, hasta que vuelva a pedir datos.
    fault: Option<(Instant, String)>,
}
/// Avisos tras los que el sonido sigue: un microcorte, otro dispositivo o no tener prioridad.
/// En Linux el hilo de audio solo termina si falta el dispositivo.
fn passing(kind: cpal::ErrorKind) -> bool {
    use cpal::ErrorKind::*;
    matches!(kind, Xrun | DeviceChanged | RealtimeDenied)
        || cfg!(target_os = "linux") && matches!(kind, BackendError | DeviceBusy)
}
impl Mixer {
    /// El aviso, si pasó un segundo y el sonido no volvió.
    fn stuck(&self) -> Option<&str> {
        let (at, text) = self.fault.as_ref()?;
        (at.elapsed() > Duration::from_secs(1)).then_some(text)
    }
    fn render<T: cpal::Sample + cpal::FromSample<f32>>(
        &mut self,
        data: &mut [T],
        channels: usize,
        latency: u64,
    ) {
        self.fault = None;
        data.fill(T::EQUILIBRIUM);
        let n = data.len() / channels;
        let [a, b] = self.lanes.each_ref();
        let (mut a, mut b) = (a.lock().unwrap(), b.lock().unwrap());
        let need = if self.loading {
            n.max(self.rate / 4)
        } else {
            n
        };
        self.loading = match &self.repeat {
            Some(r) => r.waiting,
            None => self.suspended || a.available().min(b.available()) < need,
        };
        self.history
            .push_back((self.output, self.consumed, !self.loading));
        let now = self.output.saturating_sub(latency);
        while self.history.get(1).is_some_and(|x| x.0 <= now) {
            self.history.pop_front();
        }
        let (at, pos, playing) = self.history[0];
        self.heard = self
            .heard
            .max(pos + if playing { now.saturating_sub(at) } else { 0 });
        self.output += n as u64;
        if self.loading {
            return;
        }
        for frame in data.chunks_exact_mut(channels) {
            let [[l, r], [x, y]] = match &mut self.repeat {
                Some(r) => r.next(),
                None => [a.next(), b.next()],
            };
            let pair = match self.mode {
                0 => [l, r],
                1 => [x, y],
                2 => [(l + r) * 0.5, (x + y) * 0.5],
                _ => [(l + x) * 0.5, (r + y) * 0.5],
            };
            for (v, s) in frame.iter_mut().zip(pair) {
                *v = T::from_sample((s * self.volume).clamp(-1., 1.));
            }
        }
        self.consumed += n as u64;
    }
}
pub trait Backend {
    fn clock(&self) -> Result<(f64, bool)>;
    fn controls(&self, mode: usize, volume: f32);
    fn hold_b(&self);
    fn replace(
        &mut self,
        index: usize,
        path: &Path,
        track: Option<&Track>,
        shift: f64,
    ) -> Result<()>;
    /// Repite [center − length/2, center + length/2) de A con lo ya decodificado. Se llama
    /// en cada cuadro: solo abre ffmpeg cuando falta audio.
    fn repeat(&mut self, _: &Loop, _: [Option<(&Path, &Track)>; 2]) -> Result<()> {
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loop {
    pub center: f64,
    pub length: f64,
    pub shift: f64,
}
// Margen decodificado a cada lado del tramo: mover B dentro de él se oye al instante.
const MARGIN: f64 = 4.;
const ABSENT: i64 = i64::MIN / 2;
struct Fetch {
    range: (i64, i64),
    rx: Receiver<Result<Tape>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for Fetch {
    fn drop(&mut self) {
        self.cancel.store(true, Relaxed);
    }
}
impl Fetch {
    fn start(path: &Path, track: &Track, from: i64, to: i64, rate: usize) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (path, track, stop) = (path.to_owned(), track.clone(), cancel.clone());
        thread::spawn(move || {
            if let Some(tape) = record(&path, &track, from, to, rate, &stop).transpose() {
                let _ = tx.send(tape);
            }
        });
        Self {
            range: (from, to),
            rx,
            cancel,
        }
    }
}
fn record(
    path: &Path,
    track: &Track,
    from: i64,
    to: i64,
    rate: usize,
    stop: &AtomicBool,
) -> Result<Option<Tape>> {
    let (_guard, q) = audio(path, track, from as f64 / rate as f64, rate)?;
    let need = (to - from) as usize;
    let mut data = Vec::with_capacity(need);
    while data.len() < need {
        if stop.load(Relaxed) {
            return Ok(None);
        }
        let done = {
            let mut q = q.lock().unwrap();
            if let Some(e) = &q.error {
                anyhow::bail!(e.clone())
            }
            let quiet = q.silence.min(need - data.len());
            q.silence -= quiet;
            data.resize(data.len() + quiet, [0.; 2]);
            let n = q.samples.len().min(need - data.len());
            data.extend(q.samples.drain(..n));
            q.done && q.samples.is_empty()
        };
        if done {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    Ok(Some(Tape { from, to, data }))
}
pub struct Output {
    fetch: [Option<Fetch>; 2],
    _stream: cpal::Stream,
    mix: Arc<Mutex<Mixer>>,
    error: Receiver<String>,
    start: f64,
    guards: [Option<Guard>; 2],
}
impl Output {
    pub fn open(start: f64) -> Result<Self> {
        let device = cpal::default_host()
            .default_output_device()
            .with_context(|| {
                say!(
                    "No hay dispositivo de salida de audio",
                    "No audio output device"
                )
            })?;
        let config = device.default_output_config()?;
        let rate = config.sample_rate() as usize;
        let channels = config.channels() as usize;
        ensure!(
            channels >= 2,
            say!(
                "Se necesita una salida estéreo",
                "A stereo output is required"
            )
        );
        let mix = Arc::new(Mutex::new(Mixer {
            repeat: None,
            lanes: Default::default(),
            rate,
            mode: 0,
            volume: 0.,
            loading: true,
            consumed: 0,
            heard: 0,
            suspended: true,
            output: 0,
            history: VecDeque::new(),
            fault: None,
        }));
        let (tx, error) = mpsc::channel();
        let (m, m2) = (mix.clone(), mix.clone());
        macro_rules! stream {
            ($ty:ty) => {
                device.build_output_stream(
                    config.into(),
                    move |data: &mut [$ty], info: &cpal::OutputCallbackInfo| {
                        let ts = info.timestamp();
                        let delay = ts.playback.duration_since(ts.callback);
                        m.lock().unwrap().render(
                            data,
                            channels,
                            (delay.as_secs_f64() * rate as f64).round() as u64,
                        );
                    },
                    move |e| {
                        if passing(e.kind()) {
                            let first = || (Instant::now(), e.to_string());
                            m2.lock().unwrap().fault.get_or_insert_with(first);
                        } else {
                            let _ = tx.send(e.to_string());
                        }
                    },
                    None,
                )?
            };
        }
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => stream!(f32),
            cpal::SampleFormat::I16 => stream!(i16),
            cpal::SampleFormat::I32 => stream!(i32),
            f => anyhow::bail!(say!(
                "Formato de audio no compatible: {f:?}",
                "Unsupported audio format: {f:?}"
            )),
        };
        stream.play()?;
        Ok(Self {
            _stream: stream,
            mix,
            error,
            start,
            guards: [None, None],
            fetch: [None, None],
        })
    }
}
impl Backend for Output {
    fn clock(&self) -> Result<(f64, bool)> {
        if let Ok(e) = self.error.try_recv() {
            anyhow::bail!("{e}")
        }
        let m = self.mix.lock().unwrap();
        if let Some(e) = m.stuck() {
            anyhow::bail!("{e}")
        }
        for q in &m.lanes {
            if let Some(e) = &q.lock().unwrap().error {
                anyhow::bail!(e.clone())
            }
        }
        if let Some(r) = &m.repeat {
            // Lo que suena va detrás de lo entregado: descontar esa latencia dentro de la vuelta.
            let late = (m.consumed - m.heard.min(m.consumed)) as i64;
            let phase = (r.phase as i64 - late).rem_euclid(r.len as i64);
            return Ok((
                (r.from[0] + phase) as f64 / m.rate as f64,
                r.waiting || r.missing(1),
            ));
        }
        Ok((self.start + m.heard as f64 / m.rate as f64, m.loading))
    }
    fn repeat(&mut self, l: &Loop, files: [Option<(&Path, &Track)>; 2]) -> Result<()> {
        let mix = self.mix.clone();
        let rate = mix.lock().unwrap().rate;
        let index = |t: f64| (t * rate as f64).round() as i64;
        let lo = index(l.center - l.length / 2.);
        let from = [lo, lo - index(l.shift)];
        let len = index(l.length).max(1);
        let margin = index(MARGIN);
        for (i, file) in files.iter().enumerate() {
            let (a, b) = (from[i], from[i] + len);
            // Si B ya se fue a otra parte, esa lectura no sirve: pedir la que toca.
            if self.fetch[i]
                .as_ref()
                .is_some_and(|f| a < f.range.0 || f.range.1 < b)
            {
                self.fetch[i] = None;
            }
            let ready = match self.fetch[i].as_ref().map(|f| f.rx.try_recv()) {
                Some(Ok(tape)) => Some(tape?),
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    anyhow::bail!(say!(
                        "Lectura del tramo interrumpida",
                        "Reading the section was interrupted"
                    ))
                }
                Some(Err(_)) => continue,
                None => None,
            };
            self.fetch[i] = None;
            let mut m = mix.lock().unwrap();
            let r = m.repeat.get_or_insert_with(|| Repeat {
                tapes: Default::default(),
                from,
                old: from,
                fade: 0,
                len: len as usize,
                phase: 0,
                ramp: (rate / 200).max(1),
                waiting: true,
            });
            if let Some(tape) = ready {
                r.tapes[i] = tape;
            }
            // Silencio de una pista que no estaba. Si aparece, hay que leerla.
            if file.is_some() && r.tapes[i].from == ABSENT {
                r.tapes[i] = Tape::default();
            }
            if file.is_none() {
                r.tapes[i] = Tape {
                    from: ABSENT,
                    to: -ABSENT,
                    data: vec![],
                };
            }
            // Pedir antes de llegar al borde, para que un ajuste lento no encuentre silencio.
            let near = margin / 4;
            if let Some((path, track)) = file
                && !r.tapes[i].covers(a - near, b + near)
            {
                let (a, b) = (a - margin, b + margin);
                self.fetch[i] = Some(Fetch::start(path, track, a, b, rate));
            }
        }
        let mut m = mix.lock().unwrap();
        let Some(r) = &mut m.repeat else {
            return Ok(());
        };
        let moved = from[0] != r.from[0] || len as usize != r.len;
        r.aim(from, len as usize);
        // Solo se espera al empezar o al mover el tramo. Ajustar B nunca detiene A.
        if r.waiting || moved {
            r.waiting = r.missing(0) || r.missing(1);
        }
        Ok(())
    }
    fn controls(&self, mode: usize, volume: f32) {
        let mut m = self.mix.lock().unwrap();
        m.mode = mode;
        m.volume = volume;
    }
    fn hold_b(&self) {
        self.mix.lock().unwrap().suspended = true;
    }
    fn replace(
        &mut self,
        index: usize,
        path: &Path,
        track: Option<&Track>,
        shift: f64,
    ) -> Result<()> {
        let (pos, rate) = {
            let m = self.mix.lock().unwrap();
            (self.start + m.consumed as f64 / m.rate as f64, m.rate)
        };
        let (guard, q) = if let Some(track) = track {
            audio(path, track, pos - shift, rate)?
        } else {
            (
                None,
                Arc::new(Mutex::new(Queue {
                    done: true,
                    ..Default::default()
                })),
            )
        };
        self.guards[index] = guard;
        let mut m = self.mix.lock().unwrap();
        m.lanes[index] = q;
        m.loading = true;
        if index == 1 {
            m.suspended = false
        }
        Ok(())
    }
}

pub struct Movie {
    _guard: Guard,
    frames: Receiver<Frame>,
    future: Option<Frame>,
    pub width: usize,
    pub latest: f64,
    pub discarded: usize,
    pub ended: bool,
}
impl Movie {
    pub fn open(path: &Path, v: &Video, start: f64, width: usize) -> Result<Self> {
        let (h, hdr) = video::dimensions(v, start, width)?;
        let tone = video::tone_filter(hdr);
        let filter = format!(
            "select='gte(t,{start})',settb=1/1000000,showinfo=checksum=0,scale={width}:{h}:flags=fast_bilinear,setsar=1{tone}"
        );
        let mut cmd = crate::tools::command("ffmpeg");
        cmd.args([
            "-nostdin",
            "-hide_banner",
            "-nostats",
            "-copyts",
            "-seek_timestamp",
            "1",
            "-ss",
            &(start - 0.25).max(0.).to_string(),
            "-noaccurate_seek",
            "-noautorotate",
            "-threads",
            "0",
            "-skip_loop_filter",
            "all",
            "-filter_threads",
            "0",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            &format!("0:v:{}", v.ordinal),
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &filter,
            "-fps_mode",
            "passthrough",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ]);
        let (guard, mut out, err) = spawn(&mut cmd)?;
        let (times, pts) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if line.contains("Parsed_showinfo")
                    && let Some((_, s)) = line.split_once(" pts:")
                    && let Some(n) = s
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<i64>().ok())
                    && times.send(n as f64 / 1e6).is_err()
                {
                    break;
                }
            }
        });
        let (tx, frames) = mpsc::sync_channel(5);
        thread::spawn(move || {
            for pts in pts {
                let mut rgba = vec![0; width * h * 4];
                if out.read_exact(&mut rgba).is_err()
                    || tx
                        .send(Frame {
                            rgba,
                            w: width,
                            h,
                            pts,
                            hdr,
                            tonemapped: hdr,
                        })
                        .is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            _guard: guard,
            frames,
            future: None,
            width,
            latest: start,
            discarded: 0,
            ended: false,
        })
    }

    pub fn prime(&mut self) -> Option<Frame> {
        match self.frames.try_recv() {
            Ok(f) => {
                self.latest = f.pts;
                Some(f)
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.ended = true;
                None
            }
            Err(_) => None,
        }
    }
    #[cfg(test)]
    pub fn pid(&self) -> u32 {
        self._guard.0.0.lock().unwrap().id()
    }
    pub fn present(
        &mut self,
        t: f64,
        end: f64,
        policy: &mut Presentation,
    ) -> (Option<Frame>, Option<f64>) {
        let frame = self.advance(t);
        let seek = policy.seek(t, end, self.latest, self.future.is_none() && !self.ended);
        (frame, seek)
    }
    pub fn advance(&mut self, t: f64) -> Option<Frame> {
        let mut best = None;
        while let Some(f) = self.future.take().or_else(|| match self.frames.try_recv() {
            Ok(f) => Some(f),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.ended = true;
                None
            }
        }) {
            if f.pts > t {
                self.future = Some(f);
                break;
            }
            self.latest = f.pts;
            if best.replace(f).is_some() {
                self.discarded += 1;
            }
        }
        best
    }
}

#[derive(Default)]
pub struct Presentation {
    late_since: Option<f64>,
    last_seek: Option<f64>,
}
impl Presentation {
    fn seek(&mut self, t: f64, end: f64, latest: f64, starved: bool) -> Option<f64> {
        let lag = t - latest;
        if !starved || lag <= 1.5 {
            self.late_since = None;
            return None;
        }
        // Give a slow decoder three seconds to recover before paying for a seek.
        if t - *self.late_since.get_or_insert(t) < 3.
            || self.last_seek.is_some_and(|last| t - last < 5.)
        {
            return None;
        }
        let target = t + (lag + 0.15).min(4.);
        if target >= end {
            return None;
        }
        self.last_seek = Some(t);
        self.late_since = None;
        Some(target)
    }
}

pub fn playbench(path: &Path, start: f64, seconds: f64, width: usize) -> Result<()> {
    use std::time::Instant;
    let info = probe::probe(path)?;
    let v = info.video.with_context(|| say!("Sin video", "No video"))?;
    ensure!(
        start.is_finite()
            && start >= v.start_time
            && start < info.duration
            && seconds.is_finite()
            && seconds > 0.,
        say!("Intervalo inválido", "Invalid interval")
    );
    let mut policy = Presentation::default();
    let clock = Instant::now();
    let mut movie = Movie::open(path, &v, start, width)?;
    let (mut first, mut shown, mut dropped, mut seeks) = (None, 0u64, 0, 0);
    let (mut pts, mut total, mut max, mut samples) = (None, 0., 0_f64, 0u64);
    loop {
        let elapsed = clock.elapsed().as_secs_f64();
        let t = start + elapsed;
        if elapsed >= seconds || t >= info.duration {
            break;
        }
        let (frame, seek) = movie.present(t, info.duration, &mut policy);
        if let Some(f) = frame {
            first.get_or_insert(clock.elapsed().as_secs_f64());
            shown += 1;
            pts = Some(f.pts);
        }
        if let Some(p) = pts {
            let lag = t - p;
            total += lag;
            max = max.max(lag);
            samples += 1;
        }
        if let Some(target) = seek {
            dropped += movie.discarded;
            drop(movie);
            movie = Movie::open(path, &v, target, width)?;
            seeks += 1;
        }
        let next = ((elapsed * 60.).floor() + 1.) / 60.;
        thread::sleep(Duration::from_secs_f64(next).saturating_sub(clock.elapsed()));
    }
    ensure!(
        shown > 0,
        say!(
            "Sin cuadros durante la medición",
            "No frames during the measurement"
        )
    );
    println!(
        "{}",
        serde_json::json!({"first_frame_ms":first.unwrap()*1000.,"shown":shown,"discarded":dropped+movie.discarded,"reseeks":seeks,"max_lag_ms":max*1000.,"mean_lag_ms":total*1000./samples as f64})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore]
    fn continuous() -> Result<()> {
        let path = Path::new("testdata/V_timecode.mkv");
        let v = probe::probe(path)?.video.unwrap();
        let movie = Movie::open(path, &v, 61.5, 420)?;
        let next = || {
            movie
                .frames
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .pts
        };
        let first = next();
        assert!((first - 61.52).abs() < 0.002);
        let mut last = first;
        let mut count = 1;
        while last - first < 2. {
            let pts = next();
            assert!(pts > last);
            last = pts;
            count += 1;
        }
        println!("video {first}..{last} ({count})");
        Ok(())
    }
    // Usa el dispositivo de salida real, con volumen 0.
    #[test]
    #[ignore]
    fn device_clock() -> Result<()> {
        let a = Path::new("testdata/A.mkv");
        let b = Path::new("testdata/C_truehd_minus250.mkv");
        let mut out = Output::open(30.)?;
        out.controls(2, 0.);
        out.replace(0, a, Some(&probe::probe(a)?.tracks[0]), 0.)?;
        out.replace(1, b, Some(&probe::probe(b)?.tracks[0]), -0.25)?;
        let begin = Instant::now();
        while out.clock()?.0 <= 30. {
            ensure!(begin.elapsed().as_secs() < 10, "no empezó a sonar");
            thread::sleep(Duration::from_millis(5));
        }
        let (t0, wall) = (out.clock()?.0, Instant::now());
        thread::sleep(Duration::from_secs(3));
        let (t1, loading) = out.clock()?;
        let rate = (t1 - t0) / wall.elapsed().as_secs_f64();
        println!("start {:?} t0 {t0} t1 {t1} rate {rate}", wall - begin);
        ensure!(!loading && (rate - 1.).abs() < 0.03, "velocidad {rate}");
        Ok(())
    }
    #[test]
    fn presentation_policy() {
        // Decodificador al 80 % del tiempo real durante 10 s: no se busca.
        let mut p = Presentation::default();
        let seeks = (0..600)
            .filter(|k| {
                let t = *k as f64 / 60.;
                p.seek(100. + t, 1000., 100. + 0.8 * t, true).is_some()
            })
            .count();
        assert_eq!(seeks, 0);
        // Atraso constante de 3 s: una sola búsqueda, tras la espera de gracia.
        let mut p = Presentation::default();
        let found: Vec<_> = (0..300)
            .filter_map(|k| {
                let t = 100. + k as f64 / 60.;
                p.seek(t, 1000., t - 3., true).map(|target| (t, target))
            })
            .collect();
        assert_eq!(found.len(), 1);
        assert!(found[0].0 >= 103. && found[0].1 > found[0].0);
        // Si hay un cuadro esperando, no está atascado: nunca se busca.
        let mut p = Presentation::default();
        assert!((0..600).all(|k| p.seek(100. + k as f64, 1e4, 0., false).is_none()));
    }
    #[test]
    fn un_microcorte_no_detiene() {
        use cpal::ErrorKind::*;
        assert!(
            [Xrun, DeviceChanged, RealtimeDenied]
                .into_iter()
                .all(passing)
        );
        assert!(!passing(DeviceNotAvailable) && !passing(StreamInvalidated));
        assert_eq!(passing(BackendError), cfg!(target_os = "linux"));
        let mut m = ramps(false);
        let fault = |ms| Some((Instant::now() - Duration::from_millis(ms), "x".into()));
        m.fault = fault(500);
        assert_eq!(m.stuck(), None);
        m.fault = fault(1500);
        assert_eq!(m.stuck(), Some("x"));
        // Volvió a pedir datos.
        m.render(&mut [0f32; 4], 2, 0);
        assert_eq!(m.stuck(), None);
    }
    #[test]
    fn mixer_stalls_and_recovers_together() {
        let mut m = Mixer {
            repeat: None,
            lanes: Default::default(),
            rate: 16,
            mode: 2,
            volume: 1.,
            loading: true,
            consumed: 0,
            heard: 0,
            suspended: false,
            output: 0,
            history: VecDeque::new(),
            fault: None,
        };
        let push = |q: &Shared, n, x| {
            q.lock()
                .unwrap()
                .samples
                .extend(std::iter::repeat_n([x, x], n))
        };
        push(&m.lanes[0], 8, 0.25);
        push(&m.lanes[1], 2, -0.5);
        let mut data = [1f32; 4];
        m.render(&mut data, 2, 2);
        assert_eq!(data, [0.; 4]);
        assert_eq!(m.consumed, 0);
        push(&m.lanes[1], 2, -0.5);
        m.render(&mut data, 2, 2);
        assert_eq!(data, [0.25, -0.5, 0.25, -0.5]);
        m.render(&mut data, 2, 2);
        assert_eq!(m.heard, 0);
        m.render(&mut data, 2, 2);
        assert!(m.loading);
        assert_eq!(m.heard, 2);
        m.render(&mut data, 2, 2);
        assert_eq!(m.heard, 4);
        assert_eq!(m.lanes[0].lock().unwrap().samples.len(), 4);
        push(&m.lanes[1], 4, -0.5);
        m.mode = 3;
        m.render(&mut data, 2, 2);
        assert_eq!(data, [-0.125; 4]);
        assert_eq!(m.heard, 4);
    }
    // A vale su índice / 1e4 y B lo mismo en negativo: cada muestra dice de dónde salió.
    fn ramps(waiting: bool) -> Mixer {
        let tape = |sign: f32| Tape {
            from: 0,
            to: 4000,
            data: (0..4000).map(|i| [sign * i as f32 / 1e4; 2]).collect(),
        };
        Mixer {
            repeat: Some(Repeat {
                tapes: [tape(1.), tape(-1.)],
                from: [1000, 1000],
                old: [1000, 1000],
                fade: 0,
                len: 100,
                phase: 0,
                ramp: 4,
                waiting,
            }),
            lanes: Default::default(),
            rate: 1000,
            mode: 2,
            volume: 1.,
            loading: true,
            consumed: 0,
            heard: 0,
            suspended: true,
            output: 0,
            history: VecDeque::new(),
            fault: None,
        }
    }
    #[test]
    fn loop_wraps_and_offset_only_moves_b() {
        let mut m = ramps(true);
        let mut data = [1f32; 500];
        m.render(&mut data, 2, 0);
        assert!(data.iter().all(|x| *x == 0.) && m.consumed == 0);
        m.repeat.as_mut().unwrap().waiting = false;
        m.render(&mut data, 2, 0);
        // Dos vueltas y media: la muestra 210 es la 10 de la tercera, y la costura va a cero.
        let near = |x: f32, y: f32| assert!((x - y).abs() < 1e-6, "{x} {y}");
        for i in [10, 110, 210] {
            near(data[2 * i], 0.1010);
            near(data[2 * i + 1], -0.1010);
        }
        for i in [0, 99, 100, 199, 200] {
            assert_eq!(data[2 * i], 0.);
        }
        assert_eq!(m.repeat.as_ref().unwrap().phase, 50);
        // Mover B 300 muestras: A y el cabezal siguen igual y B cambia tras el fundido.
        m.repeat.as_mut().unwrap().aim([1000, 700], 100);
        m.render(&mut data[..40], 2, 0);
        assert!(!m.loading);
        near(data[0], 0.1050);
        near(data[1], -0.1050);
        near(data[2 * 10], 0.1060);
        near(data[2 * 10 + 1], -0.0760);
        assert_eq!(m.repeat.as_ref().unwrap().phase, 70);
        // Sin datos de B suena silencio en B, no se detiene A.
        m.repeat.as_mut().unwrap().aim([1000, 9000], 100);
        m.render(&mut data[..40], 2, 0);
        assert!(!m.loading && m.repeat.as_ref().unwrap().missing(1));
        near(data[2 * 10], 0.1080);
        near(data[2 * 10 + 1], 0.);
        // Un tramo más corto deja el cabezal dentro.
        m.repeat.as_mut().unwrap().aim([1000, 1000], 30);
        assert!(m.repeat.as_ref().unwrap().phase < 30);
    }
    #[test]
    #[ignore]
    fn loop_tape_matches_playback() -> Result<()> {
        for name in ["A", "B3_start500", "C_truehd_minus250"] {
            let path = format!("testdata/{name}.mkv");
            let path = Path::new(&path);
            let t = &probe::probe(path)?.tracks[0];
            let rate = 48000;
            let stop = AtomicBool::new(false);
            let get = |from, to| record(path, t, from, to, rate, &stop);
            let whole = get(100 * 48000, 106 * 48000)?.unwrap();
            let part = get(102 * 48000, 104 * 48000)?.unwrap();
            assert_eq!(part.data.len(), 96000);
            let (mut e, mut d) = (0f64, 0f64);
            for i in part.from..part.to {
                let (x, y) = (whole.at(i)[0] as f64, part.at(i)[0] as f64);
                e += x * x;
                d += (x - y) * (x - y);
            }
            println!("{name} rms {:.6}%", (d / e).sqrt() * 100.);
            assert!(e > 0. && (d / e).sqrt() < 0.01);
            // Antes del inicio hay silencio y la pista empieza donde debe.
            let head = get(-48000, 96000)?.unwrap();
            assert_eq!(head.data.len(), 144000);
            assert!((-48000..0).all(|i| head.at(i) == [0.; 2]));
            stop.store(true, Relaxed);
            assert!(record(path, t, 0, 48000, rate, &stop)?.is_none());
        }
        Ok(())
    }
    // Usa el dispositivo de salida real, con volumen 0.
    #[test]
    #[ignore]
    fn device_loop() -> Result<()> {
        let (a, b) = (
            Path::new("testdata/A.mkv"),
            Path::new("testdata/B1_plus2500.mkv"),
        );
        let (ta, tb) = (probe::probe(a)?, probe::probe(b)?);
        let files = [Some((a, &ta.tracks[0])), Some((b, &tb.tracks[0]))];
        let mut out = Output::open(150.)?;
        out.controls(2, 0.);
        let mut l = Loop {
            center: 150.,
            length: 1.,
            shift: 2.5,
        };
        let begin = Instant::now();
        loop {
            out.repeat(&l, files)?;
            // Unos audífonos Bluetooth empiezan a sonar 0,2 s después de recibir el audio.
            let (t, loading) = out.clock()?;
            if !loading && t > 149.51 {
                break;
            }
            ensure!(begin.elapsed().as_secs() < 10, "no empezó a sonar");
            thread::sleep(Duration::from_millis(5));
        }
        let ready = begin.elapsed();
        let (mut last, mut turns, mut travel) = (out.clock()?.0, 0, 0.);
        let wall = Instant::now();
        while wall.elapsed().as_secs_f64() < 3.5 {
            // Ajuste continuo de ±0,9 s: siempre dentro de lo decodificado.
            l.shift = 2.5 + 0.9 * (wall.elapsed().as_secs_f64() * 2.).sin();
            out.repeat(&l, files)?;
            let (t, loading) = out.clock()?;
            ensure!((149.49..150.51).contains(&t), "fuera del tramo: {t}");
            ensure!(!loading && out.fetch.iter().all(Option::is_none), "recargó");
            travel += (t - last).rem_euclid(1.);
            turns += usize::from(t < last - 0.5);
            last = t;
            thread::sleep(Duration::from_millis(8));
        }
        let speed = travel / wall.elapsed().as_secs_f64();
        println!("listo en {ready:?}, {turns} vueltas, velocidad {speed:.3}");
        ensure!((3..=4).contains(&turns) && (speed - 1.).abs() < 0.04);
        // Un salto de 30 s en B se carga solo, sin detener A.
        l.shift = 32.5;
        out.repeat(&l, files)?;
        ensure!(out.fetch[1].is_some() && !out.mix.lock().unwrap().loading);
        let begin = Instant::now();
        while out.clock()?.1 {
            ensure!(begin.elapsed().as_secs() < 10, "B no cargó");
            ensure!(!out.mix.lock().unwrap().loading, "se detuvo A");
            out.repeat(&l, files)?;
            thread::sleep(Duration::from_millis(5));
        }
        println!("B tras un salto de 30 s: {:?}", begin.elapsed());
        // Ida y vuelta rápida: la lectura de la ida no puede tapar lo que ya servía.
        l.shift = 2.5;
        out.repeat(&l, files)?;
        l.shift = 32.5;
        for _ in 0..60 {
            out.repeat(&l, files)?;
            ensure!(!out.clock()?.1, "B quedó en silencio");
            thread::sleep(Duration::from_millis(5));
        }
        // Una pista que faltaba al empezar suena cuando aparece.
        out.repeat(&l, [files[0], None])?;
        out.repeat(&l, files)?;
        ensure!(out.fetch[1].is_some());
        Ok(())
    }
    fn read(name: &str, start: f64) -> Result<Vec<f64>> {
        let path = format!("testdata/{name}.mkv");
        let path = Path::new(&path);
        let slow = Arc::new(AtomicUsize::new(0));
        let (_guard, q) = stream(
            path,
            &probe::probe(path)?.tracks[0],
            start,
            48000,
            slow.clone(),
        )?;
        let mut data = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while data.len() < 240000 {
            {
                let mut q = q.lock().unwrap();
                ensure!(!q.done, "EOF {:?}", q.error);
                data.extend(q.samples.drain(..).map(|[a, b]| (a + b) as f64));
            }
            ensure!(Instant::now() < deadline, "timeout");
            thread::sleep(Duration::from_millis(2));
        }
        ensure!(slow.load(Relaxed) == 0, "Hubo vuelta atrás");
        data.truncate(240000);
        Ok(data)
    }
    /// Todo lo que suena desde `start`, y cuántas vueltas atrás hubo.
    fn drain(path: &Path, start: f64, rate: usize) -> Result<(Vec<Stereo>, usize)> {
        let slow = Arc::new(AtomicUsize::new(0));
        let t = &probe::probe(path)?.tracks[0];
        let (_guard, q) = stream(path, t, start, rate, slow.clone())?;
        let mut data = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let mut q = q.lock().unwrap();
            data.extend(q.samples.drain(..));
            if q.done {
                ensure!(q.error.is_none(), "{:?}", q.error);
                return Ok((data, slow.load(Relaxed)));
            }
            drop(q);
            ensure!(Instant::now() < deadline, "timeout");
            thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    #[ignore = "Requiere ffmpeg y testdata"]
    fn relay_mid_stream() -> Result<()> {
        use lean::tests::{Temp, cluster_at, unknown};
        let good = Path::new("testdata/A.mkv");
        let mut data = std::fs::read(good)?;
        let c = cluster_at(&data, 250);
        unknown(&mut data, c);
        let bad = Temp::new("relevo", &data);
        for rate in [48000, 44100] {
            let (a, zero) = drain(good, 230., rate)?;
            let (b, one) = drain(&bad.0, 230., rate)?;
            assert_eq!((zero, one), (0, 1));
            assert_eq!(a.len(), b.len());
            // Ventanas de 10 ms: el empalme no puede esconderse en la media.
            let worst = a
                .chunks(rate / 100)
                .zip(b.chunks(rate / 100))
                .map(|(a, b)| {
                    let d: f32 = a.iter().zip(b).map(|(x, y)| (x[0] - y[0]).powi(2)).sum();
                    (d / a.len() as f32).sqrt()
                })
                .fold(0., f32::max);
            println!("{rate}: n={} peor RMS de 10 ms={worst:e}", a.len());
            assert!(worst < 0.01);
        }
        Ok(())
    }
    #[test]
    #[ignore = "Requiere ffmpeg y testdata"]
    fn dropped_guard_kills() -> Result<()> {
        let path = Path::new("testdata/A.mkv");
        let t = &probe::probe(path)?.tracks[0];
        for ms in [0, 30, 150, 400] {
            let (guard, q) = audio(path, t, 20., 48000)?;
            thread::sleep(Duration::from_millis(ms));
            let process = Arc::downgrade(&guard.as_ref().unwrap().0);
            drop((guard, q));
            // Sin dueños del proceso: el hilo lector terminó y su Guard cerró ffmpeg.
            let start = Instant::now();
            while process.strong_count() > 0 {
                ensure!(start.elapsed().as_secs() < 3, "el hilo sigue vivo");
                thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }
    fn lag(a: &[f64], b: &[f64], radius: usize) -> isize {
        let score = |i: usize| {
            a[radius..a.len() - radius]
                .iter()
                .zip(&b[i..])
                .map(|(x, y)| x * y)
                .sum::<f64>()
        };
        (0..=2 * radius)
            .map(|i| (i, score(i)))
            .max_by(|x, y| x.1.total_cmp(&y.1))
            .unwrap()
            .0 as isize
            - radius as isize
    }
    fn compare(name: &str, offset: f64, pal: bool) -> Result<()> {
        let start = 147.5;
        let a = read("A", start)?;
        let b = read(name, start - offset / 1000.)?;
        let path = Path::new("testdata/A.mkv");
        let pcm = decode::load_range(
            path,
            &probe::probe(path)?.tracks[0],
            start,
            start + 5.,
            &Default::default(),
        )?;
        let down: Vec<_> = a.iter().step_by(6).copied().collect();
        let reference: Vec<_> = pcm.iter().map(|x| *x as f64).collect();
        let analysis = lag(&down, &reference, 32);
        // B4: la velocidad cambia el retardo en torno al punto de medida.
        let delta = if pal {
            let corrected: Vec<_> = (0..a.len())
                .map(|i| {
                    let p = 120000. + (i as f64 - 120000.) * 24000. / 25025.;
                    let j = p as usize;
                    b[j] + p.fract() * (b[j + 1] - b[j])
                })
                .collect();
            let local = lag(&a[119040..120960], &b[119040..120960], 192);
            println!("PAL local {local}");
            assert!(local.abs() <= 48);
            lag(&a, &corrected, 192)
        } else {
            lag(&a, &b, 192)
        };
        println!("{name} lag48={delta} lag8={analysis}");
        assert!(delta.abs() <= 48 && analysis.abs() <= 1);
        Ok(())
    }
    macro_rules! pair {
        ($id:ident,$name:literal,$offset:expr,$pal:expr) => {
            #[test]
            #[ignore]
            fn $id() -> Result<()> {
                compare($name, $offset, $pal)
            }
        };
    }
    pair!(b1, "B1_plus2500", 2500., false);
    pair!(b2, "B2_minus800", -800., false);
    pair!(b3, "B3_start500", -500., false);
    pair!(b4, "B4_pal_drift", 5843.9, true);
    pair!(dts, "C_dts_plus1000", 989.33, false);
    pair!(truehd, "C_truehd_minus250", -250., false);
}
