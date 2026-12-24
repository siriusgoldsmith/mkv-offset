//! Dónde están ffmpeg y ffprobe: junto al programa, incluidos en él o en el PATH.
use crate::lang::{Say, say};
use std::{path::PathBuf, process::Command, sync::OnceLock, thread};

#[cfg(feature = "portable")]
mod included;

/// La carpeta de los incluidos o por qué no se pudieron sacar. `None` si no los hay.
static INCLUDED: OnceLock<Option<Result<PathBuf, Say>>> = OnceLock::new();

/// Los saca la primera vez. Si otro hilo ya está en eso, lo espera.
fn included() -> Option<&'static PathBuf> {
    let made = INCLUDED.get_or_init(|| {
        // Las pruebas no escriben en la carpeta real.
        #[cfg(feature = "portable")]
        if !cfg!(test) {
            return Some(included::prepare());
        }
        None
    });
    made.as_ref()?.as_ref().ok()
}
/// Ruta de ffmpeg o ffprobe. El que esté junto a este ejecutable tiene prioridad.
pub fn tool(name: &str) -> PathBuf {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&file)))
        .filter(|p| p.is_file())
        .or_else(|| Some(included()?.join(&file)))
        .unwrap_or_else(|| file.into())
}
/// Para que estén listos cuanto antes sin congelar la ventana.
pub fn prepare() {
    thread::spawn(|| ["ffprobe", "ffmpeg"].map(tool));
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
/// El error de no poder iniciar `name`. Si los incluidos no se pudieron sacar, esa es la causa.
pub fn failed(name: &str, e: std::io::Error) -> anyhow::Error {
    explain(name, e, INCLUDED.get().and_then(Option::as_ref))
}
fn explain(name: &str, e: std::io::Error, made: Option<&Result<PathBuf, Say>>) -> anyhow::Error {
    if let Some(Err(cause)) = made {
        return anyhow::anyhow!(cause.clone());
    }
    anyhow::Error::from(e).context(say!(
        "No se pudo iniciar {name}. Ponlo junto a mkv-offset.exe o en el PATH",
        "Could not start {name}. Put it next to mkv-offset.exe or in the PATH"
    ))
}

#[test]
fn el_error_dice_la_causa() {
    use crate::lang::{Lang, with};
    let text = |made: Option<&Result<PathBuf, Say>>| {
        let e = explain("ffmpeg", std::io::ErrorKind::NotFound.into(), made);
        Lang::ALL.map(|l| with(l, || format!("{e:#}")))
    };
    let full = Err(say!("disco lleno", "disk full"));
    assert_eq!(text(Some(&full)), ["disco lleno", "disk full"]);
    for made in [None, Some(&Ok(PathBuf::new()))] {
        let [es, en] = text(made);
        assert!(es.starts_with("No se pudo iniciar ffmpeg. Ponlo junto a mkv-offset.exe"));
        assert!(en.starts_with("Could not start ffmpeg. Put it next to mkv-offset.exe"));
    }
}
