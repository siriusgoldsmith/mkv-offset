//! Con la feature `portable`, comprime ffmpeg y ffprobe para incluirlos en el ejecutable.
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "portable")]
    pack();
}

/// Escribe en OUT_DIR `ffmpeg.zst`, un solo flujo con los archivos seguidos, y `ffmpeg.rs`,
/// con el identificador del contenido y el nombre y tamaño de cada uno.
#[cfg(feature = "portable")]
fn pack() {
    use std::{
        fs,
        hash::{DefaultHasher, Hash, Hasher},
        io::Write,
        path::Path,
    };
    const FILES: [&str; 3] = ["ffmpeg.exe", "ffprobe.exe", "FFMPEG-LICENSE.txt"];
    let from = Path::new("dist/ffmpeg");
    for name in FILES {
        println!("cargo::rerun-if-changed={}", from.join(name).display());
    }
    let data = FILES.map(|name| {
        let path = from.join(name);
        fs::read(&path).unwrap_or_else(|e| {
            panic!(
                "La feature `portable` necesita {} en dist/ffmpeg/. No se pudo leer {}: {e}",
                FILES.join(", "),
                path.display()
            )
        })
    });
    let mut hash = DefaultHasher::new();
    (FILES, &data).hash(&mut hash);
    let sizes: Vec<_> = FILES.iter().zip(&data).map(|(n, d)| (n, d.len())).collect();

    let out = std::env::var_os("OUT_DIR").unwrap();
    let out = Path::new(&out);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let zst = fs::File::create(out.join("ffmpeg.zst")).unwrap();
    let mut zst = zstd::Encoder::new(zst, 19).unwrap();
    // ffmpeg y ffprobe son casi iguales: con una ventana que abarca el primero, el segundo
    // apenas ocupa.
    zst.long_distance_matching(true).unwrap();
    zst.window_log(28).unwrap();
    zst.include_checksum(true).unwrap();
    zst.multithread(threads).unwrap();
    for d in &data {
        zst.write_all(d).unwrap();
    }
    zst.finish().unwrap();
    let code = format!(
        "Pack {{ id: \"{:016x}\", files: &{sizes:?}, data: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/ffmpeg.zst\")) }}",
        hash.finish()
    );
    fs::write(out.join("ffmpeg.rs"), code).unwrap();
}
