# mkv-offset

**A tool for remuxing.** Take the audio or subtitles from one MKV and add them to another, in sync and without re-encoding.

mkv-offset measures how far apart the two files are, lets you check it by eye and by ear, and creates a new MKV with the synced tracks. It is not a video editor or a converter.

[**Download for Windows or Linux**](https://github.com/siriusgoldsmith/mkv-offset/releases/latest) · [Resumen en español](#resumen-en-español) · [Manual completo en español](docs/manual.es.md)

![Two aligned tracks shown as spectrograms, with the measured offset below](docs/img/main.png)

You have a remux with great video (**A**, the main video, the source to keep) and another release with the dub or subtitles you want (**B**, the source to sync). They rarely start at the same instant. mkv-offset finds the difference in milliseconds, lets you confirm it, and adds the tracks from B to a copy of A. **It never modifies the files you open.**

## Download and run

1. Download `mkv-offset.exe` (Windows) or `mkv-offset-linux-x86_64` (Linux, beta) from the [latest release](https://github.com/siriusgoldsmith/mkv-offset/releases/latest). It is a single file: there is nothing to install. On Linux, make it executable first: `chmod +x mkv-offset-linux-x86_64`.
2. Open it, and drop A (the main video) and B (the file with the audio or subtitles) on the window.
3. Click **Measure whole movie**, or **Auto-align** if B is a subtitle.
4. Click **Create MKV…** and choose the tracks. This step needs `mkvmerge`: install [MKVToolNix](https://mkvtoolnix.download) (on Linux, the `mkvtoolnix` package of your distribution), or put `mkvmerge` next to the program. Everything else works without it.

The program is not code-signed, so Windows SmartScreen may warn you the first time. The release page lists its SHA-256.

FFmpeg is inside the program. The first time it runs, it extracts it to `%LOCALAPPDATA%\mkv-offset\ffmpeg-<id>`, or `~/.local/share/mkv-offset/ffmpeg-<id>` on Linux (about 460 MB, or 360 MB on Linux), which takes a few seconds. You can delete that `ffmpeg-<id>` folder; it is created again when needed. Your settings and saved measurements are next to it.

## Requirements

| | Minimum | Recommended |
|---|---|---|
| **System** | Windows 10 or 11, 64-bit; or 64-bit x86 Linux from 2022 on, with a desktop (glibc 2.35: Ubuntu 22.04, Debian 12, Fedora 36) | Windows 11 |
| **CPU** | Any 64-bit x86 processor | 4 cores or more, especially to play 4K video |
| **GPU** | OpenGL 2.0 with its driver installed. Integrated graphics are enough | OpenGL 3.3 |
| **RAM** | 4 GB | 8 GB |
| **Disk** | About 550 MB, plus the size of each MKV you create | Movies on an SSD |

The GPU only draws the window: audio analysis and video decoding run on the CPU, so a faster card changes nothing.

Measured with two 2-hour files: about 240 MB of memory when opened, and 540 MB after analyzing all of their audio. The minimum CPU and RAM are estimates: it has been tested on one computer, with Windows 11, a Ryzen 9 5900HX and 32 GB.

The Linux version is a **beta**: it passes the same tests as the Windows one, but it has only been run on Debian 13 inside Windows (WSL), not on a real Linux desktop. Reports are welcome in [Issues](https://github.com/siriusgoldsmith/mkv-offset/issues). It uses X11 or Wayland, and ALSA for sound (`libasound2`, already present on most desktops).

## What it can do

- **Compare audio** in any format FFmpeg reads, including TrueHD, DTS-HD, E-AC-3, AC-3, AAC and FLAC.
- **Measure between different languages.** It looks for the music and effects both dubs share.
- **Measure subtitles**: tracks inside an MKV or loose `.srt`, `.ass`, `.ssa`, `.vtt`, `.sup` and `.idx` files, against A's subtitles or its voices.
- **Check the whole movie** at up to 10 points and tell apart a fixed offset, a different speed (such as PAL) and versions with different cuts, including the minute where the offset changes.
- **Play A, B or both**, in stereo, with A in one ear and B in the other, or looping a short section while you adjust.
- **Preview the video** of A, and of B with the offset applied. HDR is converted to SDR when possible.
- **Create the MKV**: keep or remove tracks from A, add tracks from B, and set their language, name and default flag.
- **Remember** the last 200 pairs of files, with undo and redo.
- **Run from the command line**, with JSON output.

## What it cannot do

- **Fix versions with different cuts.** It tells you where the offset changes, but one offset cannot sync them, so the window will not create that MKV.
- **Change the speed of audio.** If B runs at another speed it corrects subtitles only. For audio it gives you an FFmpeg command to run first.
- **Measure without something in common.** Passages that are pure dialogue or nearly silent often fail between dubs. When confidence is under 12% for audio or 20% for subtitles, it leaves the offset alone and says so.
- **Be exact against voices.** Subtitles measured against A's audio land within about ±150 ms: fine-tune by ear, or compare with a subtitle from A.
- **Promise that every result is right.** A cut in the last 12% of a movie can go unnoticed, and some dubs were mixed a few milliseconds off. Listen before you create the file.
- **Edit or convert video**, translate or edit subtitle text, or download anything.
- **Run on macOS**, or on ARM processors.

## The window

![The whole window in dark mode, using the waveform view with overlay](docs/img/dark.png)

The interface is in English and Spanish. It follows the language of your system the first time.

**Files (top).** **Open…** loads A and B; you can also drop them on the window. The menu beside each name picks the track. When B is a subtitle, a second menu on A's row picks what to compare it with.

**View.**

| Control | What it does |
|---|---|
| **Spectrogram** | Energy by frequency. Good for music and sustained sounds |
| **Waveform** | Volume over time, in **dB** or **Linear** |
| **Transients** | Where sounds start. Good for lining up drums, doors and other hits |
| **Overlay** | In **Waveform** and **Transients**, draws the other track on top with the offset applied. When B is a subtitle, it shows its lines over A |
| **View all** | Zooms out to the whole movie |
| **Initial analysis** | How many seconds to read when a file is opened |
| **Analyze view**, **Analyze all** | Reads what is still pending in view, or everything |

**Moving around.** Drag A to move through the movie, and use the wheel to zoom in or out. Drag B to change the offset. With the right or middle button you move from either lane. The first time, a note on each lane reminds you.

**Playback.** **Play** starts from the center line. **Loop section** repeats a few seconds while you adjust B, and you hear the change at once. **Listen to** chooses A, B, A on the left with B on the right, or a mix.

**Offset.** Type a value or use the buttons: 1, 10 or 100 ms, or one frame. Positive delays B, negative advances it.

**Measuring.**

| Control | What it does |
|---|---|
| **Auto-align** | Measures around the center line. **Window** is how much audio it compares, and **Range ±** how far it searches. Between two subtitles it uses the whole track |
| **Add point** | Saves the current offset as a point. Two distant points reveal a speed difference or a cut |
| **Measure whole movie** | Measures up to 10 points and gives one verdict. It finds differences of up to 5 minutes. For audio only, with at least 90 seconds in common |

**Results (bottom).** The measured points, the offset, and the `mkvmerge` and `ffmpeg` options to copy into your own commands.

**Video A (right).** The frame under the pointer or the center line, frame-by-frame buttons, **Show B too**, light or dark mode, and the language.

### Create MKV

![The Create MKV window, with tracks from A and B](docs/img/create.png)

Checked tracks from A are copied and unchecked ones are left out. A's video, chapters and attachments are always kept. Tracks from B are added already synced. If the measurement is not reliable, it warns you and asks you to confirm. It never replaces an existing file.

When it finishes, **OK** takes you back to the main window, and the bottom bar shows the name of the new file. **New** (bottom right) closes A and B so you can start with other files. Your measurements are kept, and they come back when you open the same pair again.

### Shortcuts

| Key | Action |
|---|---|
| `Space` | Play or pause |
| `R` | Loop section |
| `V` | Next view |
| `←` `→` | Move B 1 ms (`Shift`: 10 ms, `Ctrl`: one frame) |
| `Ctrl+Z`, `Ctrl+Y` | Undo, redo |

## How it works

1. **Reading.** It finds the audio track inside the MKV and skips the video, so it reads only a small part of the file. If a file does not allow it, FFmpeg reads it directly. FFmpeg decodes that audio to 8 kHz mono, in 10-second blocks.
2. **Comparing.** For each point it cross-correlates A and B around the current offset to find the shift where they match best, together with a confidence value. Between dubs, it uses the parts of the sound that both share.
3. **Checking.** Points spread along the movie show whether the offset is constant, drifts with speed (`t_A = r × t_B + d`) or jumps at a cut.
4. **Creating.** `mkvmerge` copies the tracks without re-encoding and applies the offset. The result is written to a temporary file, checked, and only then given its final name.

Offset means `t_A − t_B` on the container's timeline, the same value `mkvmerge --sync` takes. In the tests, added audio landed within 0.7 ms of the requested offset, and subtitles within 0.1 ms. `mkvmerge` works in whole milliseconds, so rounding is part of that error.

[SPEC.md](SPEC.md) has the technical details, in Spanish.

## Command line

```powershell
.\mkv-offset.exe A.mkv B.mkv                                   # open the window with both files
.\mkv-offset.exe measure-all A.mkv 0 B.mkv 0                   # measure the whole movie
.\mkv-offset.exe measure A.mkv 0 B.mkv 0 --at 600 --at 3000    # measure at given seconds
.\mkv-offset.exe measure-subs A.mkv s:0 B.srt                  # measure subtitles
.\mkv-offset.exe remux A.mkv B.mkv --offset 2500 --tracks a:0,s:1 --drop a:1 -o out.mkv
```

On Linux, use `./mkv-offset-linux-x86_64` instead of `.\mkv-offset.exe`.

Tracks count from 0 within each type: `a:0` is the first audio and `s:0` the first subtitle. In `remux`, `--tracks` adds tracks from B and `--drop` removes tracks from A. Unlike the window, `remux` does not check for cuts, how reliable your offset is, or whether any audio is left.

## Building

You need [Rust](https://rustup.rs) 1.99 or later. On Windows, also the Visual Studio C++ build tools. On Linux, a C compiler, `pkg-config` and the ALSA headers: `sudo apt install build-essential pkg-config libasound2-dev` on Debian or Ubuntu.

```powershell
git clone https://github.com/siriusgoldsmith/mkv-offset
cd mkv-offset
cargo build --release
```

The program is `target\release\mkv-offset.exe`, or `target/release/mkv-offset` on Linux. This build looks for `ffmpeg` and `ffprobe` next to the program, then in the PATH.

To get the single file with FFmpeg inside, put `ffmpeg.exe`, `ffprobe.exe` and `FFMPEG-LICENSE.txt` in `dist\ffmpeg\` (on Linux, `ffmpeg`, `ffprobe` and `FFMPEG-LICENSE.txt` in `dist/ffmpeg-linux/`) and run:

```powershell
cargo build --release --features portable
```

The first time it compresses those files, which takes a few minutes. [linux.yml](.github/workflows/linux.yml) is the exact recipe for the published Linux file.

`cargo test` runs the quick tests. The rest need sample files: [testdata/README.md](testdata/README.md) explains how to generate them.

## License

mkv-offset is [MIT](LICENSE). The release also contains FFmpeg and FFprobe, which are separate programs under the GPLv3: on Windows, the 9.1 "full" build from [gyan.dev](https://www.gyan.dev/ffmpeg/builds/); on Linux, the 9.1 GPL build from [FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds). Their source code is at [ffmpeg.org](https://ffmpeg.org/download.html) and in those two projects, and their license is attached to each release.

## Resumen en español

**mkv-offset es una herramienta para hacer remux:** pasa el audio o los subtítulos de un MKV (B) a otro (A), sincronizados y sin recodificar. Mide cuántos milisegundos hay que moverlos para que calcen y crea un MKV nuevo con las pistas elegidas. No es un editor ni un conversor de video, y nunca modifica los archivos que abres.

- **Para usarlo:** descarga `mkv-offset.exe` (Windows) o `mkv-offset-linux-x86_64` (Linux, beta) de la [última versión](https://github.com/siriusgoldsmith/mkv-offset/releases/latest), ábrelo, suelta A y B en la ventana y pulsa **Medir toda la película** (o **Auto-alinear**, si B es un subtítulo). No hay que instalar nada; en Linux, antes dale permiso con `chmod +x`. Solo **Crear MKV…** necesita MKVToolNix.
- **Requiere:** Windows 10 u 11 de 64 bits, o un Linux x86 de 64 bits de 2022 o posterior (glibc 2.35), 4 GB de RAM (mejor 8 GB) y una gráfica con OpenGL 2.0; la integrada basta.
- **Puede:** comparar pistas en distintos idiomas, medir subtítulos, detectar otra velocidad o cortes distintos, y reproducir A y B juntos para comprobar.
- **No puede:** arreglar versiones con cortes distintos, cambiar la velocidad del audio ni funcionar en macOS.

La interfaz también está en español. Todo lo demás está en el [manual completo](docs/manual.es.md).
