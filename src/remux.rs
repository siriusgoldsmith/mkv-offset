//! Crea un MKV nuevo con mkvmerge: lo de A, salvo lo que se quite, más las pistas elegidas de B. No depende de la interfaz.
//! Lo único que se borra es el temporal propio (`Temp`), y nada se renombra encima de otro archivo.
use crate::{
    lang::{Say, say, t, tf},
    system::EXE,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf, absolute},
    process::{self, Child, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub mod judge;
#[cfg_attr(windows, path = "remux/windows.rs")]
#[cfg_attr(target_os = "linux", path = "remux/linux.rs")]
mod sys;

/// mkvmerge junto a este ejecutable, en el PATH o, en Windows, instalado con MKVToolNix.
pub fn find() -> Option<PathBuf> {
    let local = env::current_exe()
        .ok()
        .and_then(|p| Some(p.parent()?.to_owned()));
    local
        .into_iter()
        .chain(sys::folders())
        .map(|p| p.join(format!("mkvmerge{EXE}")))
        .find(|p| p.is_absolute() && p.is_file())
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Video,
    Audio,
    Subtitle,
    Other,
}
use Kind::*;
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: u64,
    pub kind: Kind,
    pub ordinal: usize,
    pub codec: String,
    pub codec_id: String,
    pub language: String,
    pub name: String,
    pub default: bool,
    pub forced: bool,
    pub channels: Option<u64>,
    pub bytes: Option<u64>,
}
#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub size: u64,
    pub duration: Option<f64>,
    pub tracks: Vec<Entry>,
    pub fonts: Vec<u64>,
    pub attachments: usize,
    pub chapters: usize,
    pub titled: bool,
    pub charset: Option<String>,
}
// Idioma sin región y con un solo código: spa y es-419 son «es».
fn base(s: &str) -> String {
    const SAME: &str = "es spa,en eng,fr fra fre,de deu ger,pt por,it ita,zh zho chi,ja jpn,ko kor,ru rus,nl nld dut,ar ara,pl pol,sv swe,da dan,fi fin,no nor,nb nob,cs ces cze,el ell gre,tr tur,hi hin,ca cat,eu eus baq,gl glg,he heb,hu hun,hr hrv scr,sr srp scc,sl slv,sk slk slo,bg bul,mk mkd mac,lt lit,lv lav,et est,is isl ice,ms msa may,bn ben,ta tam,te tel,ka kat geo,hy hye arm,sq sqi alb,ro ron rum,th tha,uk ukr,id ind,vi vie,fa fas per,la lat";
    let s = s.split(['-', '_']).next().unwrap_or_default();
    let s = s.to_ascii_lowercase();
    SAME.split(',')
        .find(|group| group.split(' ').any(|x| x == s))
        .map_or(s.clone(), |group| group[..2].into())
}
impl Source {
    pub fn locate(
        &self,
        kind: Kind,
        ordinal: usize,
        language: &str,
        total: usize,
    ) -> Option<&Entry> {
        let mut tracks = self.tracks.iter().filter(|t| t.kind == kind);
        if tracks.clone().count() != total {
            return None;
        }
        let t = tracks.nth(ordinal)?;
        let (a, b) = (base(language), base(&t.language));
        (a == b || matches!(a.as_str(), "" | "und") || matches!(b.as_str(), "" | "und"))
            .then_some(t)
    }
    fn entry(&self, id: u64) -> Option<&Entry> {
        self.tracks.iter().find(|t| t.id == id)
    }
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn parse(data: &[u8], path: PathBuf, size: u64) -> Result<Source> {
    let v: Value = serde_json::from_slice(data).with_context(|| {
        say!(
            "Respuesta inválida de mkvmerge",
            "Invalid response from mkvmerge"
        )
    })?;
    ensure!(list(&v["errors"]).is_empty(), "mkvmerge: {}", v["errors"]);
    ensure!(
        !list(&v["tracks"]).is_empty(),
        say!(
            "mkvmerge no reconoce {}",
            "mkvmerge does not recognize {}",
            path.display()
        )
    );
    let mut tracks: Vec<Entry> = vec![];
    for t in v["tracks"]
        .as_array()
        .with_context(|| say!("Sin pistas", "No tracks"))?
    {
        let kind = match string(&t["type"]) {
            "audio" => Audio,
            "video" => Video,
            "subtitles" => Subtitle,
            _ => Other,
        };
        let p = &t["properties"];
        let bytes = &p["tag_number_of_bytes"];
        tracks.push(Entry {
            id: t["id"]
                .as_u64()
                .with_context(|| say!("Falta ID", "Missing ID"))?,
            kind,
            ordinal: tracks.iter().filter(|x| x.kind == kind).count(),
            codec: string(&t["codec"]).into(),
            codec_id: string(&p["codec_id"]).into(),
            language: ["language_ietf", "language"]
                .into_iter()
                .map(|k| string(&p[k]))
                .find(|s| !s.is_empty())
                .unwrap_or("und")
                .into(),
            name: string(&p["track_name"]).into(),
            default: p["default_track"] == true,
            forced: p["forced_track"] == true,
            channels: p["audio_channels"].as_u64(),
            bytes: bytes.as_u64().or_else(|| string(bytes).parse().ok()),
        });
    }
    let attachments = list(&v["attachments"]);
    let fonts = attachments
        .iter()
        .filter(|x| {
            let mime = string(&x["content_type"]).to_ascii_lowercase();
            mime.starts_with("font/")
                || mime.contains("font")
                || matches!(
                    string(&x["file_name"])
                        .rsplit('.')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .as_str(),
                    "ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2"
                )
        })
        .filter_map(|x| x["id"].as_u64())
        .collect();
    let p = &v["container"]["properties"];
    Ok(Source {
        path,
        size,
        duration: p["duration"].as_f64().map(|d| d / 1e9),
        tracks,
        fonts,
        attachments: attachments.len(),
        chapters: list(&v["chapters"])
            .iter()
            .map(|c| c["num_entries"].as_u64().unwrap_or(0) as usize)
            .sum(),
        titled: !string(&p["title"]).is_empty(),
        charset: None,
    })
}
pub fn identify(tool: &Path, path: &Path) -> Result<Source> {
    inspect(tool, path, &Control::new())
}
fn inspect(tool: &Path, path: &Path, c: &Control) -> Result<Source> {
    let path = absolute(path)?;
    let size = fs::metadata(&path)?.len();
    let mut data = vec![];
    let code = c.run(
        sys::mkvmerge(tool).arg("-J").arg(&path),
        false,
        |mut out| {
            out.read_to_end(&mut data)?;
            Ok(())
        },
    )?;
    ensure!(
        matches!(code, Some(0 | 1)),
        "mkvmerge: {}",
        String::from_utf8_lossy(&data)
    );
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let mut s = parse(&data, path, size)?;
    if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") {
        let sub = crate::probe::Sub {
            codec: ext,
            ..Default::default()
        };
        crate::subs::load(&s.path, &sub, &Default::default(), &mut |c| {
            s.charset = Some(c.charset.unwrap_or("UTF-8").into())
        })?;
    }
    Ok(s)
}
#[derive(Clone, Debug)]
pub struct Added {
    pub id: u64,
    pub language: String,
    pub name: String,
    pub default: bool,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sync {
    pub ms: i64,
    pub ratio: Option<(i64, i64)>,
}
#[derive(Clone, Debug)]
pub struct Plan {
    pub a: Source,
    pub b: Source,
    pub sync: Sync,
    pub tracks: Vec<Added>,
    /// Audios y subtítulos de A que no se copian.
    pub without: Vec<u64>,
    pub output: PathBuf,
}
impl Plan {
    /// Pistas de A que quedan.
    fn kept(&self) -> impl Iterator<Item = &Entry> + Clone {
        self.a
            .tracks
            .iter()
            .filter(|t| !self.without.contains(&t.id))
    }
}

/// Subtítulos con estilos: necesitan las fuentes adjuntas.
pub fn styled(codec_id: &str) -> bool {
    matches!(codec_id, "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA")
}
fn arguments(plan: &Plan, temp: &Path) -> Vec<OsString> {
    let Plan {
        a, b, sync, tracks, ..
    } = plan;
    let order = plan
        .kept()
        .map(|t| format!("0:{}", t.id))
        .chain(tracks.iter().map(|t| format!("1:{}", t.id)))
        .collect::<Vec<_>>()
        .join(",");
    let mut args: Vec<OsString> = vec![
        "--gui-mode".into(),
        "--output-charset".into(),
        "UTF-8".into(),
        "-o".into(),
        temp.into(),
        "--track-order".into(),
        order.into(),
    ];
    if !a.titled {
        args.extend(["--title".into(), "".into()])
    }
    let kind = |t: &Added| b.entry(t.id).unwrap().kind;
    for t in plan.kept() {
        if t.default && tracks.iter().any(|x| x.default && kind(x) == t.kind) {
            args.extend(["--default-track-flag".into(), format!("{}:0", t.id).into()]);
        }
    }
    let select = |args: &mut Vec<OsString>, yes: &str, no: &str, ids: Vec<String>| {
        if ids.is_empty() {
            args.push(no.into())
        } else {
            args.extend([yes.into(), ids.join(",").into()])
        }
    };
    const KINDS: [(Kind, &str, &str); 2] = [(Audio, "-a", "-A"), (Subtitle, "-s", "-S")];
    for (k, yes, no) in KINDS {
        let of_kind = |t: &&Entry| t.kind == k;
        let left: Vec<_> = plan.kept().filter(of_kind).collect();
        if left.len() < a.tracks.iter().filter(of_kind).count() {
            let ids = left.iter().map(|t| t.id.to_string()).collect();
            select(&mut args, yes, no, ids);
        }
    }
    args.push(a.path.clone().into());
    args.extend(["--no-chapters", "--no-global-tags", "-D", "-B"].map(OsString::from));
    for (k, yes, no) in KINDS {
        select(
            &mut args,
            yes,
            no,
            tracks
                .iter()
                .filter(|t| kind(t) == k)
                .map(|t| t.id.to_string())
                .collect(),
        );
    }
    let ass = tracks
        .iter()
        .any(|t| kind(t) == Subtitle && styled(&b.entry(t.id).unwrap().codec_id));
    select(
        &mut args,
        "-m",
        "-M",
        b.fonts.iter().filter(|_| ass).map(u64::to_string).collect(),
    );
    let mut delay = sync.ms.to_string();
    if let Some((n, d)) = sync.ratio {
        delay.push_str(&format!(",{n}/{d}"))
    }
    for t in tracks {
        let mut add = |flag: &str, value: &str| {
            args.extend([flag.into(), format!("{}:{value}", t.id).into()])
        };
        add("--language", &t.language);
        add("--track-name", &t.name);
        add("--default-track-flag", if t.default { "1" } else { "0" });
        add("--sync", &delay);
        if let Some(cs) = &b.charset {
            add("--sub-charset", cs)
        }
    }
    args.push(b.path.clone().into());
    args
}
const MB: u64 = 1_000_000;
pub fn needed(plan: &Plan) -> u64 {
    let b = &plan.b;
    let removed = plan
        .without
        .iter()
        .filter_map(|id| plan.a.entry(*id)?.bytes);
    let mut size = removed.fold(plan.a.size, u64::saturating_sub);
    for t in plan.tracks.iter().filter_map(|x| b.entry(x.id)) {
        let estimate = if t.kind == Audio {
            b.duration.map_or(b.size, |d| (d * MB as f64).ceil() as u64)
        } else {
            64 * MB
        };
        size = size.saturating_add(t.bytes.unwrap_or(b.size.min(estimate)));
    }
    size.saturating_add(size / 100).saturating_add(64 * MB)
}
fn named(path: &Path, suffix: &str) -> PathBuf {
    let mut stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    while sys::length(&stem) + sys::length(suffix) + 4 > 255 {
        stem.pop();
    }
    path.with_file_name(format!("{stem}{suffix}.mkv"))
}
pub fn suggest(a: &Path) -> PathBuf {
    for n in 1u64.. {
        let number = if n == 1 {
            String::new()
        } else {
            format!(" {n}")
        };
        let path = named(a, &tf!(" (sincronizado{number})", " (synced{number})"));
        if fs::symlink_metadata(&path).is_err() {
            return path;
        }
    }
    unreachable!()
}
fn same(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(fs::canonicalize(a)? == fs::canonicalize(b)?
        || sys::identity(&File::open(a)?)? == sys::identity(&File::open(b)?)?)
}
pub fn check_output(output: &Path, a: &Path, b: &Path) -> Result<PathBuf> {
    let raw = output
        .to_str()
        .with_context(|| say!("Nombre inválido", "Invalid name"))?;
    sys::check_name(raw)?;
    let mut out = output.to_owned();
    if !raw.to_ascii_lowercase().ends_with(".mkv") {
        out.as_mut_os_string().push(".mkv")
    }
    let name = out
        .file_name()
        .with_context(|| say!("Falta nombre", "Missing name"))?;
    ensure!(
        sys::length(&name.to_string_lossy()) <= 255,
        say!("Nombre demasiado largo", "Name too long")
    );
    let out = absolute(out)?;
    ensure!(
        out.parent().is_some_and(Path::is_dir),
        say!(
            "La carpeta de destino no existe",
            "The destination folder does not exist"
        )
    );
    match fs::symlink_metadata(&out) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(out),
        Err(e) => Err(e.into()),
        Ok(_) => {
            for (letter, path) in [("A", a), ("B", b)] {
                if same(&out, path).unwrap_or(false) {
                    bail!(say!(
                        "El destino es el archivo {letter}. Elige otro nombre",
                        "The destination is file {letter}. Choose another name"
                    ))
                }
            }
            bail!(say!(
                "Ya existe {}. Elige otro nombre",
                "{} already exists. Choose another name",
                out.display()
            ))
        }
    }
}
fn retry(start: Instant) -> bool {
    if start.elapsed() >= Duration::from_secs(2) {
        return false;
    }
    thread::sleep(Duration::from_millis(50));
    true
}
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp {
    path: PathBuf,
    file: Option<File>,
    id: Option<sys::Id>,
    armed: bool,
}
impl Temp {
    fn new(dir: &Path) -> Result<Self> {
        let ns = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        // Algunas unidades virtuales no saben dar su ruta real.
        let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
        let path = dir.join(format!(
            "mkv-offset-{}-{ns}-{}.tmp",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = sys::create(&path).with_context(|| {
            say!(
                "No se puede escribir en {}",
                "Cannot write to {}",
                dir.display()
            )
        })?;
        let mut temp = Self {
            path,
            id: None,
            file: None,
            armed: true,
        };
        temp.id = Some(sys::identity(&file)?);
        temp.file = Some(file);
        sys::hold(&mut temp.file, &temp.path)?;
        Ok(temp)
    }
    fn publish(&mut self, out: &Path, c: &Control) -> Result<PathBuf> {
        let dir = self.path.parent().unwrap();
        let start = Instant::now();
        let mut n = 1u64;
        sys::release(&mut self.file);
        loop {
            c.check()?;
            let dest = if n == 1 {
                out.to_owned()
            } else {
                named(out, &format!(" ({n})"))
            };
            let path = dir.join(dest.file_name().unwrap());
            let id = sys::identity_at(&self.path);
            if id.is_err() && retry(start) {
                continue;
            }
            ensure!(
                Some(id?) == self.id,
                say!("Cambió el temporal", "The temporary file changed")
            );
            match sys::publish(&self.path, &path) {
                Ok(left) => {
                    self.armed = left;
                    return Ok(dest);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                Err(e) if sys::busy(&e) && retry(start) => (),
                Err(e) => return Err(e.into()),
            }
        }
    }
    /// Borra el temporal. Devuelve false si no se pudo y sigue en el disco.
    fn discard(&mut self) -> bool {
        if !std::mem::take(&mut self.armed) {
            return true;
        }
        sys::release(&mut self.file);
        sys::delete(&self.path, self.id)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        self.discard();
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Working(u8),
    Checking,
    Done { path: PathBuf, warnings: Vec<Say> },
    Cancelled,
    Failed(Say),
}
struct Control {
    state: Mutex<State>,
    process: Mutex<(bool, Option<Child>)>,
}
impl Control {
    fn new() -> Self {
        Self {
            state: Mutex::new(State::Working(0)),
            process: Mutex::new((false, None)),
        }
    }
    fn check(&self) -> Result<()> {
        ensure!(
            !self.process.lock().unwrap().0,
            say!("Cancelado", "Cancelled")
        );
        Ok(())
    }
    fn cancel(&self) {
        let mut p = self.process.lock().unwrap();
        p.0 = true;
        if let Some(child) = &mut p.1 {
            sys::kill(child);
        }
    }
    fn set(&self, state: State) {
        *self.state.lock().unwrap() = state
    }
    /// El código de salida, o `None` si lo mató una señal.
    fn run(
        &self,
        cmd: &mut Command,
        low: bool,
        read: impl FnOnce(ChildStdout) -> Result<()>,
    ) -> Result<Option<i32>> {
        self.check()?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, _group) = sys::spawn(cmd, low)?;
        let out = child.stdout.take().unwrap();
        {
            let mut p = self.process.lock().unwrap();
            if p.0 {
                sys::kill(&mut child);
            }
            p.1 = Some(child);
        }
        let result = read(out);
        loop {
            let mut p = self.process.lock().unwrap();
            let child = p.1.as_mut().unwrap();
            if result.is_err() {
                sys::kill(child);
            }
            if let Some(status) = child.try_wait()? {
                p.1 = None;
                result?;
                return Ok(status.code());
            }
            drop(p);
            thread::sleep(Duration::from_millis(10))
        }
    }
}
static JOBS: Mutex<Vec<Weak<Control>>> = Mutex::new(Vec::new());
/// Al terminar el programa desde fuera: cancela todo y espera hasta 4 s a que se borren los
/// temporales.
fn cancel_all() {
    let jobs: Vec<_> = JOBS
        .lock()
        .unwrap()
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    let start = Instant::now();
    for c in &jobs {
        c.cancel()
    }
    while start.elapsed() < Duration::from_secs(4)
        && jobs.iter().any(|c| {
            matches!(
                *c.state.lock().unwrap(),
                State::Working(_) | State::Checking
            )
        })
    {
        thread::sleep(Duration::from_millis(20))
    }
}
pub struct Job {
    control: Arc<Control>,
    output: PathBuf,
    worker: Option<JoinHandle<()>>,
}
impl Job {
    pub fn state(&self) -> State {
        // Un hilo caído sin avisar no debe parecer trabajo pendiente.
        let ended = self.worker.as_ref().is_none_or(JoinHandle::is_finished);
        match self.control.state.lock().unwrap().clone() {
            State::Working(_) | State::Checking if ended => {
                State::Failed(say!("Proceso interrumpido", "Process interrupted"))
            }
            state => state,
        }
    }
    pub fn output(&self) -> &Path {
        &self.output
    }
    pub fn busy(&self) -> bool {
        matches!(self.state(), State::Working(_) | State::Checking)
    }
    pub fn cancel(&self) {
        self.control.cancel()
    }
    /// Se pidió cancelar y aún no termina.
    pub fn cancelling(&self) -> bool {
        self.busy() && self.control.check().is_err()
    }
}
#[cfg(test)]
impl Job {
    /// Un trabajo que ya terminó así.
    pub fn ended(state: State, output: PathBuf) -> Self {
        let control = Arc::new(Control::new());
        *control.state.lock().unwrap() = state;
        Self {
            control,
            output,
            worker: None,
        }
    }
    /// Un trabajo que sigue mientras viva ese hilo.
    pub fn running(worker: JoinHandle<()>, output: PathBuf) -> Self {
        let mut job = Self::ended(State::Working(40), output);
        job.worker = Some(worker);
        job
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
        // Un disco o una red colgados no deben congelar la ventana al cerrar.
        let start = Instant::now();
        while self.worker.as_ref().is_some_and(|h| !h.is_finished())
            && start.elapsed() < Duration::from_secs(10)
        {
            thread::sleep(Duration::from_millis(5));
        }
    }
}
pub fn start(tool: &Path, mut plan: Plan) -> Result<Job> {
    ensure!(
        !plan.tracks.is_empty(),
        say!("Elige alguna pista", "Choose a track")
    );
    let mut defaults = vec![];
    for (i, t) in plan.tracks.iter().enumerate() {
        let kind = plan
            .b
            .entry(t.id)
            .with_context(|| say!("Pista inexistente", "No such track"))?
            .kind;
        ensure!(
            matches!(kind, Audio | Subtitle),
            say!("Solo audio o subtítulos", "Audio or subtitles only")
        );
        ensure!(
            !plan.tracks[..i].iter().any(|x| x.id == t.id),
            say!("Pista repetida", "Repeated track")
        );
        ensure!(
            kind != Audio || plan.sync.ratio.is_none(),
            say!(
                "Estirar los tiempos del audio lo daña. Conviértelo antes con el comando de ffmpeg que muestra el programa",
                "Stretching audio timestamps damages it. Convert it first with the ffmpeg command the program shows"
            )
        );
        if t.default {
            ensure!(
                !defaults.contains(&kind),
                say!(
                    "Solo una predeterminada por tipo",
                    "Only one default track per type"
                )
            );
            defaults.push(kind)
        }
    }
    for (i, id) in plan.without.iter().enumerate() {
        let t = plan
            .a
            .entry(*id)
            .with_context(|| say!("Pista inexistente en A", "No such track in A"))?;
        ensure!(
            matches!(t.kind, Audio | Subtitle),
            say!(
                "De A solo se quitan audios o subtítulos",
                "Only audio or subtitles can be removed from A"
            )
        );
        ensure!(
            !plan.without[..i].contains(id),
            say!("Pista de A repetida", "Repeated track from A")
        );
    }
    ensure!(
        plan.sync.ratio.is_none_or(|(n, d)| n > 0 && d > 0),
        say!("Razón inválida", "Invalid ratio")
    );
    plan.a.path = absolute(&plan.a.path)?;
    plan.b.path = absolute(&plan.b.path)?;
    plan.output = check_output(&plan.output, &plan.a.path, &plan.b.path)?;
    static WATCHING: OnceLock<bool> = OnceLock::new();
    ensure!(
        *WATCHING.get_or_init(sys::watch_end),
        say!(
            "No se pudo proteger el cierre de consola",
            "Could not handle closing the console"
        )
    );
    let control = Arc::new(Control::new());
    {
        let mut jobs = JOBS.lock().unwrap();
        jobs.retain(|j| j.strong_count() > 0);
        jobs.push(Arc::downgrade(&control));
    }
    let c = control.clone();
    let tool = tool.to_owned();
    let output = plan.output.clone();
    let worker = thread::Builder::new().spawn(move || {
        let result = work(&tool, &plan, &c, sys::free);
        c.set(match result {
            Ok(done) => done,
            Err(_) if c.check().is_err() => State::Cancelled,
            Err(e) => State::Failed(Say::of(|| format!("{e:#}"))),
        });
    })?;
    Ok(Job {
        control,
        output,
        worker: Some(worker),
    })
}

fn work(tool: &Path, p: &Plan, c: &Control, space: fn(&Path) -> Option<u64>) -> Result<State> {
    c.check()?;
    let out = check_output(&p.output, &p.a.path, &p.b.path)?;
    // Otro archivo con el mismo nombre tendría otras pistas en esos IDs.
    for (letter, s) in [("A", &p.a), ("B", &p.b)] {
        ensure!(
            fs::metadata(&s.path)?.len() == s.size,
            say!(
                "{letter} cambió después de leer sus pistas. Cierra esta ventana y pulsa «Crear MKV…» de nuevo",
                "{letter} changed after its tracks were read. Close this window and click \"Create MKV…\" again"
            )
        )
    }
    let mut temp = Temp::new(out.parent().unwrap())?;
    if let Some(bytes) = space(temp.path.parent().unwrap())
        && bytes < needed(p)
    {
        bail!(say!(
            "Falta espacio en el disco de destino: libera al menos {:.1} GB",
            "Not enough space on the destination drive: free up at least {:.1} GB",
            ((needed(p) - bytes) as f64 / 1e8).ceil() / 10.
        ))
    }
    let result = build(tool, p, c, &out, &mut temp);
    if let Err(e) = &result
        && !temp.discard()
    {
        return Ok(State::Failed(say!(
            "{e:#}. No se pudo borrar el archivo temporal {}: bórralo a mano",
            "{e:#}. Could not delete the temporary file {}: delete it yourself",
            temp.path.display()
        )));
    }
    result
}
fn build(tool: &Path, p: &Plan, c: &Control, out: &Path, temp: &mut Temp) -> Result<State> {
    let mut warnings = vec![];
    let mut errors = vec![];
    let mut percent = 0;
    let code = c.run(
        sys::mkvmerge(tool).args(arguments(p, &temp.path)),
        true,
        |out| {
            for line in BufReader::new(out).split(b'\n') {
                let bytes = line?;
                let line = String::from_utf8_lossy(&bytes);
                let line = line.trim();
                if let Some(progress) = line
                    .strip_prefix("#GUI#progress ")
                    .and_then(|v| v.strip_suffix('%'))
                    .and_then(|v| v.parse().ok())
                {
                    percent = progress;
                    c.set(State::Working(progress))
                } else if let Some(w) = line.strip_prefix("#GUI#warning ") {
                    warnings.push(Say::of(|| w.to_owned()))
                } else if let Some(e) = line.strip_prefix("#GUI#error ") {
                    errors.push(e.to_owned())
                }
            }
            Ok(())
        },
    )?;
    c.check()?;
    let closed = || {
        say!(
            "mkvmerge se cerró antes de terminar",
            "mkvmerge closed before finishing"
        )
    };
    let code = code.with_context(closed)?;
    ensure!(
        matches!(code, 0 | 1),
        say!(
            "mkvmerge ({code}): {}",
            "mkvmerge ({code}): {}",
            if errors.is_empty() {
                t!(
                    "terminó sin explicar el error",
                    "ended without explaining the error"
                )
                .into()
            } else {
                errors.join("\n")
            }
        )
    );
    // Windows también da código 1 a un proceso que alguien cerró a la fuerza.
    ensure!(
        percent == 100 && (code == 0 || !warnings.is_empty()),
        closed()
    );
    c.set(State::Checking);
    ensure!(
        fs::metadata(&temp.path)?.len() > 0,
        say!("MKV vacío", "Empty MKV")
    );
    let result = inspect(tool, &temp.path, c)?;
    let expected = p
        .kept()
        .map(|t| t.kind)
        .chain(p.tracks.iter().map(|t| p.b.entry(t.id).unwrap().kind));
    ensure!(
        result.tracks.iter().map(|t| t.kind).eq(expected)
            && result.attachments >= p.a.attachments
            && result.chapters >= p.a.chapters,
        say!(
            "El MKV no conserva las pistas, capítulos o adjuntos esperados",
            "The MKV is missing expected tracks, chapters or attachments"
        )
    );
    if let (Some(a), Some(b)) = (p.a.duration, result.duration)
        && b < a - 1.
    {
        warnings.push(say!(
            "El archivo nuevo dura {b:.0} s y A declara {a:.0} s: {}",
            "The new file lasts {b:.0} s and A declares {a:.0} s: {}",
            if p.without.is_empty() {
                t!("comprueba que A esté completo", "check that A is complete")
            } else {
                t!(
                    "si no es por las pistas quitadas, comprueba que A esté completo",
                    "if the removed tracks are not the reason, check that A is complete"
                )
            }
        ))
    }
    let path = temp.publish(out, c)?;
    if !temp.discard() {
        warnings.push(say!(
            "No se pudo borrar el archivo temporal {}: bórralo a mano",
            "Could not delete the temporary file {}: delete it yourself",
            temp.path.display()
        ))
    }
    if path != out {
        warnings.push(say!(
            "El destino ya existía. Se guardó como {}",
            "The destination already existed. Saved as {}",
            path.display()
        ))
    }
    Ok(State::Done { path, warnings })
}
fn usage() -> Say {
    say!(
        "Uso: mkv-offset remux A.mkv B.mkv --offset 2500 [--ratio 25025/24000] --tracks a:0,s:1 [--drop a:1,s:0] -o salida.mkv",
        "Usage: mkv-offset remux A.mkv B.mkv --offset 2500 [--ratio 25025/24000] --tracks a:0,s:1 [--drop a:1,s:0] -o output.mkv"
    )
}
/// Pistas escritas como a:0,s:1.
fn pick<'a>(source: &'a Source, names: &str) -> Result<Vec<&'a Entry>> {
    let one = |name: &str| {
        let (k, n) = name.split_once(':').with_context(usage)?;
        let kind = match k {
            "a" => Audio,
            "s" => Subtitle,
            _ => bail!(usage()),
        };
        let n = n.parse::<usize>().with_context(usage)?;
        source
            .tracks
            .iter()
            .find(|t| t.kind == kind && t.ordinal == n)
            .with_context(|| {
                say!(
                    "Pista inexistente: {name} en {}",
                    "No such track: {name} in {}",
                    source.path.display()
                )
            })
    };
    names.split(',').map(one).collect()
}
pub fn cli(args: &[String]) -> Result<()> {
    ensure!(matches!(args.len(), 9 | 11 | 13), usage());
    let mut opts = std::collections::HashMap::new();
    for pair in args[3..].as_chunks::<2>().0 {
        let k = pair[0].as_str();
        ensure!(
            matches!(k, "--offset" | "--ratio" | "--tracks" | "--drop" | "-o")
                && !pair[1].is_empty()
                && opts.insert(k, pair[1].as_str()).is_none(),
            usage()
        );
    }
    let ms = opts
        .get("--offset")
        .with_context(usage)?
        .parse::<f64>()
        .with_context(usage)?
        .round();
    ensure!((i64::MIN as f64..-(i64::MIN as f64)).contains(&ms), usage());
    let ms = ms as i64;
    let ratio = if let Some(r) = opts.get("--ratio") {
        let (n, d) = r.split_once('/').with_context(usage)?;
        Some((
            n.parse().with_context(usage)?,
            d.parse().with_context(usage)?,
        ))
    } else {
        None
    };
    let output = PathBuf::from(opts.get("-o").with_context(usage)?);
    let names = opts.get("--tracks").with_context(usage)?;
    let tool = find().with_context(|| {
        say!(
            "No se encontró mkvmerge. Instala MKVToolNix o deja mkvmerge{EXE} junto a mkv-offset{EXE}",
            "mkvmerge was not found. Install MKVToolNix or put mkvmerge{EXE} next to mkv-offset{EXE}"
        )
    })?;
    let a = identify(&tool, Path::new(&args[1]))?;
    let b = identify(&tool, Path::new(&args[2]))?;
    let tracks: Vec<_> = pick(&b, names)?
        .into_iter()
        .map(|t| Added {
            id: t.id,
            language: t.language.clone(),
            name: t.name.clone(),
            default: false,
        })
        .collect();
    let without = match opts.get("--drop") {
        Some(names) => pick(&a, names)?.iter().map(|t| t.id).collect(),
        None => vec![],
    };
    let ids: Vec<_> = tracks.iter().map(|t| t.id).collect();
    let job = start(
        &tool,
        Plan {
            a,
            b,
            tracks,
            without,
            output,
            sync: Sync { ms, ratio },
        },
    )?;
    loop {
        match job.state() {
            State::Working(v) => eprint!("{}", tf!("\rAvance: {v:3}%", "\rProgress: {v:3}%")),
            State::Checking => eprint!("{}", t!("\rComprobando…", "\rChecking…     ")),
            State::Done { path, warnings } => {
                eprintln!("{}", t!("\rCompletado   ", "\rDone          "));
                let warnings: Vec<_> = warnings.iter().map(Say::to_string).collect();
                println!(
                    "{}",
                    json!({"output":path,"offset_ms":ms,"tracks":ids,"warnings":warnings})
                );
                return Ok(());
            }
            State::Failed(e) => bail!(e),
            State::Cancelled => {
                sys::wait_for_end();
                bail!(say!("Cancelado", "Cancelled"))
            }
        }
        thread::sleep(Duration::from_millis(100))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang;
    pub struct Dir(pub PathBuf);
    impl Dir {
        pub fn new() -> Self {
            let dir = env::temp_dir().join(format!(
                "remux-unit-{}-{}",
                process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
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
    fn sample() -> Plan {
        let b=parse(br#"{"container":{"properties":{"duration":5000000000}},"tracks":[
 {"id":3,"type":"audio","properties":{"language":"spa","language_ietf":"es-419","tag_number_of_bytes":"100","default_track":true}},
 {"id":9,"type":"subtitles","properties":{"codec_id":"S_TEXT/ASS","forced_track":true,"tag_number_of_bytes":200}}],
 "attachments":[{"id":7,"file_name":"font.TTF"},{"id":8,"file_name":"foto.jpg"}],"chapters":[{"num_entries":3}]}"#,absolute("B.mkv").unwrap(),100*MB).unwrap();
        let mut a = b.clone();
        a.path = absolute("A.mkv").unwrap();
        Plan {
            a,
            b,
            output: "final.mkv".into(),
            tracks: vec![Added {
                id: 3,
                language: "es".into(),
                name: "@archivo".into(),
                default: true,
            }],
            without: vec![],
            sync: Sync {
                ms: 2500,
                ratio: None,
            },
        }
    }
    #[test]
    fn pistas() {
        let mut p = sample();
        assert_eq!(p.b.locate(Audio, 0, "spa", 1).unwrap().id, 3);
        assert!(p.b.locate(Audio, 0, "eng", 1).is_none());
        assert!(p.b.locate(Audio, 0, "und", 2).is_none());
        assert_eq!(p.b.fonts, [7]);
        assert_eq!(p.b.chapters, 3);
        assert!(p.b.tracks[1].forced);
        assert_eq!(p.b.tracks[1].bytes, Some(200));
        assert_eq!(needed(&p), 165 * MB + 101);
        p.b.tracks[0].bytes = None;
        assert_eq!(needed(&p), 170_050_000);
        p.tracks[0].id = 9;
        p.b.tracks[1].bytes = None;
        assert_eq!(needed(&p), 229_640_000);
        // De A solo se descuenta lo que se sabe cuánto ocupa.
        p = sample();
        p.a.tracks[0].bytes = Some(10 * MB);
        p.a.tracks[1].bytes = None;
        let all = needed(&p);
        p.without = vec![9];
        assert_eq!(needed(&p), all);
        p.without = vec![3, 9];
        assert_eq!(needed(&p), all - 10_100_000);
        // Las pistas de la línea de comandos.
        let ids = |names: &str| {
            let found = pick(&p.a, names).map_err(|e| e.to_string())?;
            Ok::<Vec<u64>, String>(found.iter().map(|t| t.id).collect())
        };
        assert_eq!(ids("s:0,a:0").unwrap(), [9, 3]);
        for wrong in ["", "a", "a:", "a:x", "v:0", "a:0,", "a:0;s:0", "a:0, s:0"] {
            assert_eq!(ids(wrong).unwrap_err(), *usage(), "{wrong}");
        }
        assert!(ids("a:1").unwrap_err().contains("a:1 en"));
        // Lo que no se puede quitar de A.
        let refuse = |without: &[u64]| {
            let mut p = p.clone();
            p.a.tracks.push(Entry {
                id: 0,
                kind: Video,
                ..p.a.tracks[0].clone()
            });
            p.without = without.to_vec();
            start(Path::new("no-existe.exe"), p)
                .err()
                .unwrap()
                .to_string()
        };
        assert!(refuse(&[5]).contains("inexistente en A"));
        assert!(refuse(&[0]).contains("solo se quitan"));
        assert!(refuse(&[3, 3]).contains("repetida"));
    }
    #[test]
    fn errores_en_ingles() {
        let e = parse(b"nada", "A.mkv".into(), 1).unwrap_err();
        let State::Failed(kept) = State::Failed(Say::of(|| format!("{e:#}"))) else {
            unreachable!()
        };
        assert!(kept.starts_with("Respuesta inválida de mkvmerge: "));
        lang::with(lang::Lang::En, || {
            assert!(kept.starts_with("Invalid response from mkvmerge: "));
            assert!(usage().ends_with("-o output.mkv"));
        });
    }
    #[test]
    fn opciones() {
        let mut p = sample();
        let args = |p: &Plan| {
            arguments(p, Path::new("temp"))
                .into_iter()
                .map(|x| x.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        let v = args(&p);
        for pair in [
            ["--title", ""],
            ["--track-order", "0:3,0:9,1:3"],
            ["--sync", "3:2500"],
            ["--default-track-flag", "3:0"],
            ["--default-track-flag", "3:1"],
            ["--track-name", "3:@archivo"],
            ["-a", "3"],
        ] {
            assert!(v.windows(2).any(|x| x == pair))
        }
        assert!(v.iter().any(|x| x == "-M"));
        p.tracks[0].id = 9;
        p.sync = Sync {
            ms: -3,
            ratio: Some((25, 24)),
        };
        p.b.charset = Some("UTF-8".into());
        let v = args(&p);
        for pair in [
            ["--sub-charset", "9:UTF-8"],
            ["--sync", "9:-3,25/24"],
            ["-m", "7"],
            ["-s", "9"],
        ] {
            assert!(v.windows(2).any(|x| x == pair))
        }
        // Quitar pistas de A: lo que va delante de su ruta.
        p = sample();
        let path = p.a.path.to_str().unwrap().to_owned();
        let of_a = |p: &Plan| {
            let v = args(p);
            let end = v.iter().position(|x| *x == path).unwrap();
            v[5..end].join(" ")
        };
        let full = "--track-order 0:3,0:9,1:3 --title  --default-track-flag 3:0";
        assert_eq!(of_a(&p), full);
        p.a.tracks.push(Entry {
            id: 12,
            ordinal: 1,
            ..p.a.tracks[0].clone()
        });
        p.a.tracks.push(Entry {
            id: 13,
            kind: Other,
            ..p.a.tracks[0].clone()
        });
        for (without, expected) in [
            (
                vec![3],
                "--track-order 0:9,0:12,0:13,1:3 --title  --default-track-flag 12:0 -a 12",
            ),
            (vec![3, 12], "--track-order 0:9,0:13,1:3 --title  -A"),
            (
                vec![9],
                "--track-order 0:3,0:12,0:13,1:3 --title  --default-track-flag 3:0 --default-track-flag 12:0 -S",
            ),
            (vec![9, 12, 3], "--track-order 0:13,1:3 --title  -A -S"),
        ] {
            p.without = without;
            assert_eq!(of_a(&p), expected);
        }
    }
    #[test]
    fn rutas() -> Result<()> {
        let dir = Dir::new();
        let d = &dir.0;
        let a = d.join("A.mkv");
        let b = d.join("B.mkv");
        fs::write(&a, "a")?;
        fs::write(&b, "b")?;
        fs::hard_link(&a, d.join("alias.mkv"))?;
        fs::create_dir(d.join("carpeta.mkv"))?;
        fs::write(d.join("otro.mkv"), "c")?;
        let check = |s: &str| check_output(&d.join(s), &a, &b);
        for n in ["A.mkv", "alias.mkv"] {
            assert!(check(n).unwrap_err().to_string().contains("archivo A"))
        }
        assert!(
            check(if cfg!(windows) {
                r"carpeta.mkv\..\b.MKV"
            } else {
                "carpeta.mkv/../B.mkv"
            })
            .unwrap_err()
            .to_string()
            .contains("archivo B")
        );
        for n in ["otro", "carpeta", "", "a\tb", "a\0b"] {
            assert!(check(n).is_err(), "{n}")
        }
        // Solo Windows los prohíbe.
        for n in [
            "A.mkv:x.mkv",
            "LPT3.txt",
            "aux",
            "CON",
            "fin.",
            "fin ",
            "a?",
        ] {
            assert_eq!(check(n).is_err(), cfg!(windows), "{n}")
        }
        assert_eq!(check("Peli 2.0")?, d.join("Peli 2.0.mkv"));
        // El límite de 255 es de letras en Windows y de bytes en Linux.
        let most = if cfg!(windows) { 251 } else { 125 };
        assert!(check(&"ñ".repeat(most)).is_ok());
        assert!(check(&"ñ".repeat(most + 1)).is_err());
        let long = suggest(&d.join(format!("{}.mkv", "ñ".repeat(most))));
        assert_eq!(check_output(&long, &a, &b)?, long);
        Ok(())
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn rutas_de_linux() -> Result<()> {
        let dir = Dir::new();
        let d = &dir.0;
        let a = d.join("Que? Parte 1: X.mkv");
        fs::write(&a, "a")?;
        let name = suggest(&a);
        assert_eq!(name, d.join("Que? Parte 1: X (sincronizado).mkv"));
        assert_eq!(check_output(&name, &a, &a)?, name);
        for n in [".", "..", "x/..", "x/", r"x\"] {
            let e = check_output(&d.join(n), &a, &a);
            assert_eq!(e.is_err(), n != r"x\", "{n}");
        }
        Ok(())
    }
    #[test]
    fn temporal() -> Result<()> {
        let d = Dir::new();
        let out = d.0.join("salida.mkv");
        fs::write(&out, "antes")?;
        let mut t = Temp::new(&d.0)?;
        let path = t.path.clone();
        drop(t);
        assert!(!path.exists());
        t = Temp::new(&d.0)?;
        let result = t.publish(&out, &Control::new())?;
        drop(t);
        assert_eq!(result, d.0.join("salida (2).mkv"));
        assert!(result.exists());
        assert_eq!(fs::read_to_string(out)?, "antes");
        Ok(())
    }
    pub fn real(dir: &Path) -> Result<(PathBuf, Plan)> {
        let tool = find().context("Falta mkvmerge")?;
        let a = identify(&tool, Path::new("testdata/C_truehd_minus250.mkv"))?;
        let b = identify(&tool, Path::new("testdata/B1_plus2500.mkv"))?;
        let mut p = sample();
        p.tracks[0].id = b.tracks.iter().find(|t| t.kind == Audio).unwrap().id;
        p.a = a;
        p.b = b;
        p.output = dir.join("nuevo.mkv");
        Ok((tool, p))
    }
    fn stop(cancel: bool) -> Result<()> {
        let d = Dir::new();
        let (tool, p) = real(&d.0)?;
        let job = start(&tool, p)?;
        let start = Instant::now();
        let merge = loop {
            if let Some(child) = &job.control.process.lock().unwrap().1 {
                break sys::tests::Watched::new(child.id());
            }
            ensure!(
                job.busy() && start.elapsed() < Duration::from_secs(120),
                "{:?}",
                job.state()
            );
            thread::sleep(Duration::from_millis(1))
        };
        thread::sleep(Duration::from_millis(25));
        if cancel {
            job.cancel();
            while job.busy() {
                thread::sleep(Duration::from_millis(5))
            }
            assert_eq!(job.state(), State::Cancelled)
        }
        drop(job);
        assert!(merge.ended());
        assert_eq!(fs::read_dir(&d.0)?.count(), 0);
        Ok(())
    }
    #[test]
    #[ignore = "Requiere mkvmerge y testdata"]
    fn cancelar() -> Result<()> {
        stop(true)
    }
    // Desde el Administrador de tareas, mkvmerge termina con código 1: parece una advertencia.
    #[test]
    #[ignore = "Requiere mkvmerge y testdata"]
    fn cierre_forzado() -> Result<()> {
        let d = Dir::new();
        let (tool, p) = real(&d.0)?;
        let job = start(&tool, p)?;
        while job.busy() {
            if let Some(child) = &mut job.control.process.lock().unwrap().1 {
                child.kill()?;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let State::Failed(e) = job.state() else {
            bail!("{:?}", job.state())
        };
        assert!(e.contains("antes de terminar"), "{e}");
        assert_eq!(fs::read_dir(&d.0)?.count(), 0);
        Ok(())
    }
    #[test]
    #[ignore = "Requiere mkvmerge y testdata"]
    fn quitar() -> Result<()> {
        let d = Dir::new();
        let (tool, mut p) = real(&d.0)?;
        // Ningún archivo de testdata trae varios audios y subtítulos: se unen dos.
        let input = d.0.join("entrada.mkv");
        let [chapters, tags, font] =
            ["capitulos.txt", "etiquetas.xml", "letra.ttf"].map(|n| d.0.join(n));
        fs::write(&chapters, "CHAPTER01=00:00:00.000\nCHAPTER01NAME=Uno\n")?;
        fs::write(
            &tags,
            "<Tags><Tag><Targets/><Simple><Name>PRUEBA</Name><String>sí</String></Simple></Tag></Tags>",
        )?;
        fs::write(&font, "fuente")?;
        let made = Command::new(&tool)
            .arg("-o")
            .arg(&input)
            .arg("--chapters")
            .arg(&chapters)
            .arg("--global-tags")
            .arg(&tags)
            .arg("--attach-file")
            .arg(&font)
            .args(["testdata/A.mkv", "-D", "testdata/S_A.mkv"])
            .output()?;
        ensure!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stdout)
        );
        p.a = identify(&tool, &input)?;
        let ids = |s: &Source, k: Kind| -> Vec<u64> {
            let tracks = s.tracks.iter().filter(|t| t.kind == k);
            tracks.map(|t| t.id).collect()
        };
        let (audio, subs) = (ids(&p.a, Audio), ids(&p.a, Subtitle));
        assert!(audio.len() >= 2 && subs.len() >= 2, "{:?}", p.a.tracks);
        let global = |path: &Path| -> Result<Value> {
            let out = Command::new(&tool).arg("-J").arg(path).output()?;
            Ok(serde_json::from_slice::<Value>(&out.stdout)?["global_tags"].clone())
        };
        assert!(!list(&global(&input)?).is_empty());
        let originals = [input.clone(), p.b.path.clone()];
        let snapshot = || {
            originals.each_ref().map(|f| {
                (
                    fs::metadata(f).unwrap().modified().unwrap(),
                    fs::read(f).unwrap(),
                )
            })
        };
        let before = snapshot();
        // Una de cada tipo y luego todas.
        for (n, without) in [vec![audio[0], subs[1]], [audio, subs].concat()]
            .into_iter()
            .enumerate()
        {
            p.without = without;
            p.output = d.0.join(format!("nuevo {n}.mkv"));
            let job = start(&tool, p.clone())?;
            while job.busy() {
                thread::sleep(Duration::from_millis(5))
            }
            let State::Done { path, .. } = job.state() else {
                bail!("{:?}", job.state())
            };
            let new = identify(&tool, &path)?;
            let key = |t: &Entry| {
                let text = [&t.codec_id, &t.language, &t.name].map(String::clone);
                (t.kind, text, t.channels, t.bytes)
            };
            let (last, rest) = new.tracks.split_last().unwrap();
            let left: Vec<_> = p.kept().map(key).collect();
            assert_eq!(left.len(), p.a.tracks.len() - p.without.len());
            assert_eq!(rest.iter().map(key).collect::<Vec<_>>(), left);
            assert_eq!((last.kind, last.name.as_str()), (Audio, "@archivo"));
            assert_eq!((new.chapters, new.attachments), (1, 1));
            assert_eq!(global(&path)?, global(&input)?);
        }
        assert!(before == snapshot(), "Cambió un original");
        Ok(())
    }
    #[test]
    #[ignore = "Requiere mkvmerge y testdata"]
    fn cerrar() -> Result<()> {
        stop(false)
    }
    #[test]
    #[ignore = "Requiere mkvmerge y testdata"]
    fn fallos() -> Result<()> {
        let d = Dir::new();
        let (tool, mut p) = real(&d.0)?;
        assert!(
            work(&tool, &p, &Control::new(), |_| Some(0))
                .unwrap_err()
                .to_string()
                .contains("GB")
        );
        let size = std::mem::replace(&mut p.a.size, 1);
        let e = work(&tool, &p, &Control::new(), sys::free).unwrap_err();
        assert!(e.to_string().contains("A cambió"), "{e:#}");
        p.a.size = size;
        p.tracks[0].language = "zz-!!".into();
        let e = work(&tool, &p, &Control::new(), sys::free).unwrap_err();
        assert!(e.to_string().contains("zz-!!"), "{e:#}");
        assert_eq!(fs::read_dir(&d.0)?.count(), 0);
        Ok(())
    }
}
