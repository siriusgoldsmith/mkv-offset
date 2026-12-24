//! ffmpeg y ffprobe dentro del ejecutable (feature `portable`). Se sacan una vez a
//! `%LOCALAPPDATA%\mkv-offset\ffmpeg-<id>` y después se reutilizan.
use crate::lang::{Say, say};
use anyhow::Result;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
    thread,
    time::Duration,
};

struct Pack<'a> {
    /// Identifica el contenido: 16 cifras hexadecimales.
    id: &'a str,
    files: &'a [(&'a str, u64)],
    /// Los archivos seguidos, en un solo flujo zstd.
    data: &'a [u8],
}
static PACK: Pack = include!(concat!(env!("OUT_DIR"), "/ffmpeg.rs"));

pub fn prepare() -> Result<PathBuf, Say> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let bases: Vec<_> = local
        .into_iter()
        .chain([std::env::temp_dir()])
        .map(|b| b.join("mkv-offset"))
        .collect();
    let dir = PACK.unpack_first(&bases, std::process::id())?;
    // Con un archivo abierto, Windows no deja renombrar la carpeta: así otra versión no la borra
    // mientras este programa siga abierto.
    if let Ok(file) = fs::File::open(dir.join(PACK.files[0].0)) {
        let _ = IN_USE.set(file);
    }
    Ok(dir)
}
static IN_USE: OnceLock<fs::File> = OnceLock::new();

/// Se borra sola: si todo salió bien, ya tiene otro nombre.
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Pack<'_> {
    /// En la primera de `bases` donde se pueda. Si en ninguna, dice por qué en cada una.
    fn unpack_first(&self, bases: &[PathBuf], pid: u32) -> Result<PathBuf, Say> {
        let mut errors = vec![];
        for base in bases {
            match self.unpack(base, pid) {
                Ok(dir) => return Ok(dir),
                Err(e) => {
                    let dir = base.display();
                    errors.push(say!(
                        "No se pudo preparar ffmpeg en {dir}: {e:#}",
                        "Could not prepare ffmpeg in {dir}: {e:#}"
                    ))
                }
            }
        }
        Err(Say::of(|| {
            errors
                .iter()
                .map(Say::to_string)
                .collect::<Vec<_>>()
                .join(". ")
        }))
    }
    fn unpack(&self, base: &Path, pid: u32) -> Result<PathBuf> {
        let dir = base.join(format!("ffmpeg-{}", self.id));
        if self.bad(&dir).next().is_some() {
            fs::create_dir_all(base)?;
            let temp = Temp(base.join(format!("ffmpeg-{}.{pid}.tmp", self.id)));
            // Windows reutiliza los números de proceso: puede ser un resto de otra vez.
            let _ = fs::remove_dir_all(&temp.0);
            fs::create_dir(&temp.0)?;
            self.write(&temp.0)?;
            self.place(&temp.0, &dir)?;
        }
        self.clean(base);
        Ok(dir)
    }
    /// Los que faltan en `dir` o no miden lo que deben.
    fn bad(&self, dir: &Path) -> impl Iterator<Item = &str> {
        self.files
            .iter()
            .filter(move |(name, size)| {
                !fs::metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.len() == *size)
            })
            .map(|(name, _)| *name)
    }
    fn write(&self, dir: &Path) -> Result<()> {
        let mut data = zstd::Decoder::with_buffer(self.data)?;
        // La ventana con que los comprime build.rs. Por defecto se admite hasta 27.
        data.window_log_max(28)?;
        for &(name, size) in self.files {
            let mut file = fs::File::create(dir.join(name))?;
            let n = io::copy(&mut io::Read::take(&mut data, size), &mut file)?;
            anyhow::ensure!(n == size, say!("datos incompletos", "incomplete data"));
            // Tras un corte de luz podría quedar con su tamaño pero sin contenido, y eso no se
            // vuelve a comprobar.
            file.sync_all()?;
        }
        // Llegar al final comprueba la suma de verificación.
        io::copy(&mut data, &mut io::sink())?;
        Ok(())
    }
    fn place(&self, temp: &Path, dir: &Path) -> Result<()> {
        let mut tries = 0;
        while let Err(e) = fs::rename(temp, dir) {
            if dir.exists() {
                // Otra ventana terminó antes, y no falta nada, o estaba dañada. De a un archivo:
                // los buenos pueden estar en uso.
                for name in self.bad(dir) {
                    fs::rename(temp.join(name), dir.join(name))?;
                }
                break;
            }
            // Un antivirus puede retener unos segundos los ejecutables recién escritos.
            if tries == 50 {
                return Err(e.into());
            }
            tries += 1;
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
    /// Borra las carpetas de otras versiones y los restos de procesos que murieron a mitad.
    fn clean(&self, base: &Path) {
        for entry in fs::read_dir(base).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str().and_then(|n| n.strip_prefix("ffmpeg-")) else {
                continue;
            };
            let (id, rest) = name.split_once('.').unwrap_or((name, ""));
            let ours = id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit());
            let Ok(meta) = entry.metadata() else { continue };
            if !ours || !meta.is_dir() {
                continue;
            }
            let path = entry.path();
            let temp = rest.strip_suffix(".tmp");
            if temp.is_some_and(|t| t == "old" || t.parse::<u32>().is_ok()) {
                let age = meta.modified().ok().and_then(|t| t.elapsed().ok());
                if age.is_some_and(|a| a > Duration::from_secs(3600)) {
                    let _ = fs::remove_dir_all(path);
                }
            } else if rest.is_empty() && id != self.id {
                // En uso no se puede renombrar: así queda entera y no a medio borrar.
                let old = path.with_extension("old.tmp");
                if fs::rename(&path, &old).is_ok() {
                    let _ = fs::remove_dir_all(old);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lang::{Lang, with},
        memory::tests::Dir,
    };
    use std::time::SystemTime;

    const ID: &str = "0123456789abcdef";
    const FILES: [(&str, u64); 3] = [("ffmpeg.exe", 300_000), ("ffprobe.exe", 5), ("L.txt", 3)];
    fn content() -> [Vec<u8>; 3] {
        let long = (0..300_000u32)
            .map(|i| (i.wrapping_mul(i) >> 7) as u8)
            .collect();
        [long, b"probe".into(), b"GPL".into()]
    }
    fn data() -> Vec<u8> {
        zstd::encode_all(&content().concat()[..], 3).unwrap()
    }
    fn small(data: &[u8]) -> Pack<'_> {
        Pack {
            id: ID,
            files: &FILES,
            data,
        }
    }
    fn check(dir: &Path) {
        for ((name, _), bytes) in FILES.iter().zip(content()) {
            assert!(fs::read(dir.join(name)).unwrap() == bytes, "{name}");
        }
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
    }
    fn names(base: &Path) -> Vec<String> {
        let mut all: Vec<_> = fs::read_dir(base)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }
    fn times(dir: &Path) -> [SystemTime; 3] {
        FILES.map(|(n, _)| fs::metadata(dir.join(n)).unwrap().modified().unwrap())
    }

    #[test]
    fn se_sacan_una_vez_y_lo_danado_se_rehace() {
        let tmp = Dir::new("incluidos");
        let base = tmp.0.join("nueva");
        let data = data();
        let dir = small(&data).unpack(&base, 1).unwrap();
        assert_eq!(dir, base.join(format!("ffmpeg-{ID}")));
        check(&dir);
        // La segunda vez ni se leen los datos.
        let before = times(&dir);
        assert_eq!(small(b"").unpack(&base, 1).unwrap(), dir);
        assert_eq!(times(&dir), before);
        // Con un archivo de menos o de otro tamaño.
        fs::remove_file(dir.join("ffprobe.exe")).unwrap();
        small(&data).unpack(&base, 1).unwrap();
        check(&dir);
        fs::write(dir.join("ffmpeg.exe"), "a medias").unwrap();
        small(&data).unpack(&base, 1).unwrap();
        check(&dir);
        // Vacía, y con un resto de un proceso con el mismo número.
        fs::remove_dir_all(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        let rest = base.join(format!("ffmpeg-{ID}.1.tmp"));
        fs::create_dir(&rest).unwrap();
        fs::write(rest.join("sobra"), "").unwrap();
        small(&data).unpack(&base, 1).unwrap();
        check(&dir);
        assert_eq!(names(&base), [format!("ffmpeg-{ID}")]);
    }
    #[test]
    fn varias_ventanas_a_la_vez() {
        let tmp = Dir::new("incluidos-juntas");
        let data = data();
        for round in 0..10 {
            let base = tmp.0.join(round.to_string());
            // En la mitad de las vueltas, la carpeta ya está pero dañada.
            if round % 2 == 1 {
                let dir = base.join(format!("ffmpeg-{ID}"));
                fs::create_dir_all(&dir).unwrap();
                fs::write(dir.join("ffmpeg.exe"), "a medias").unwrap();
            }
            thread::scope(|s| {
                for pid in 0..4 {
                    let (base, data) = (&base, &data);
                    s.spawn(move || check(&small(data).unpack(base, pid).unwrap()));
                }
            });
            assert_eq!(names(&base), [format!("ffmpeg-{ID}")]);
        }
    }
    #[test]
    fn solo_se_borra_lo_de_otras_versiones() {
        let tmp = Dir::new("incluidos-limpieza");
        let base = &tmp.0;
        let old = "ffmpeg-00000000000000aa";
        let make = |name: &str| {
            fs::create_dir(base.join(name)).unwrap();
            fs::write(base.join(name).join("algo"), "x").unwrap();
        };
        let recent = format!("{old}.7.tmp");
        let dead = format!("{old}.8.tmp");
        let copy = format!("{old}.copia.tmp");
        let used = "ffmpeg-00000000000000cc";
        for name in [old, &recent, &dead, &copy, used, "ffmpeg-mio", "otra"] {
            make(name);
        }
        // Otra versión abierta.
        let in_use = fs::File::open(base.join(used).join("algo")).unwrap();
        fs::write(base.join("ajustes.json"), "{}").unwrap();
        fs::write(base.join("ffmpeg-00000000000000bb"), "archivo").unwrap();
        // Una carpeta no se abre para cambiarle la fecha sin este permiso.
        use std::os::windows::fs::OpenOptionsExt;
        for name in [&dead, &copy] {
            fs::OpenOptions::new()
                .write(true)
                .custom_flags(0x02000000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(base.join(name))
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(2 * 3600))
                .unwrap();
        }
        small(&data()).unpack(base, 1).unwrap();
        let mut left = [
            recent.as_str(),
            &copy,
            used,
            "ffmpeg-00000000000000bb",
            "ffmpeg-0123456789abcdef",
            "ffmpeg-mio",
            "otra",
            "ajustes.json",
        ];
        left.sort();
        assert_eq!(names(base), left);
        assert!(base.join(used).join("algo").exists());
        // Al cerrarse, la siguiente vez se borra.
        drop(in_use);
        small(b"").unpack(base, 1).unwrap();
        assert!(!base.join(used).exists());
    }
    #[test]
    fn si_no_se_puede_se_usa_la_otra_carpeta() {
        let tmp = Dir::new("incluidos-imposible");
        // Un archivo donde tendría que ir la carpeta.
        let file = tmp.0.join("archivo");
        fs::write(&file, "").unwrap();
        let bad = [file.join("uno"), file.join("dos")];
        let good = tmp.0.join("buena");
        let data = data();
        let dir = small(&data)
            .unpack_first(&[bad[0].clone(), good.clone()], 1)
            .unwrap();
        assert!(dir.starts_with(&good));
        check(&dir);
        let e = small(&data).unpack_first(&bad, 1).unwrap_err();
        for (lang, start) in Lang::ALL.into_iter().zip([
            "No se pudo preparar ffmpeg en",
            "Could not prepare ffmpeg in",
        ]) {
            with(lang, || {
                for dir in &bad {
                    // Con la causa de Windows detrás.
                    let start = format!("{start} {}: ", dir.display());
                    let (_, cause) = e.split_once(&start).unwrap_or_else(|| panic!("{e}"));
                    assert!(cause.contains("os error"), "{e}");
                }
            });
        }
        // Con los datos dañados tampoco queda nada a medias.
        let base = tmp.0.join("cortada");
        assert!(small(&data[..data.len() / 2]).unpack(&base, 1).is_err());
        assert!(names(&base).is_empty());
    }
    /// Los de verdad.
    #[test]
    fn los_incluidos_son_los_de_dist() {
        let tmp = Dir::new("incluidos-reales");
        let dir = PACK.unpack(&tmp.0, 1).unwrap();
        for &(name, size) in PACK.files {
            let bytes = fs::read(dir.join(name)).unwrap();
            assert_eq!(bytes.len() as u64, size);
            assert!(bytes == fs::read(Path::new("dist/ffmpeg").join(name)).unwrap());
        }
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
    }
}
