# testdata

Generados con `generate.sh` (ffmpeg 9.1). Duración ~300 s. Video gris 160x90 en todos. No modificar.

Los `.mkv` no están en el repositorio (pesan unos 380 MB). Para crearlos, con `ffmpeg` en el PATH, desde Git Bash:

```sh
cd testdata
sh generate.sh
sh generate_remux_codecs.sh
sh generate_cuts.sh
sh generate_dubs.sh
python generate_subs.py
```

El último necesita NumPy y, para `S_pgs.mkv`, MKVToolNix.

Convención: `offset = t_A - t_B` (positivo = retrasar B). Tolerancia ±2 ms.

| Archivo | Pistas de audio (índice relativo) | Caso | Offset esperado vs `A.mkv` pista 0 |
|---|---|---|---|
| `A.mkv` | 0: AC3 eng "Original" (TID 1); 1: E-AC3 spa "Latino", pasabajos 2.5 kHz (TID 2) | referencia | — |
| `B1_plus2500.mkv` | 0: FLAC 44.1 kHz (TID 1), otra mezcla + ruido | contenido empieza 2.5 s después | **+2500 ms** en todo punto |
| `B2_minus800.mkv` | 0: AAC (TID 1) | 0.8 s de silencio al inicio | **−800 ms** en todo punto |
| `B3_start500.mkv` | 0: AC3 (TID 1), `start_time` del stream = 0.5 s | audio idéntico, arranca en t=0.5 del contenedor | **−500 ms** (si da 0, se está ignorando `start_time`) |
| `B4_pal_drift.mkv` | 0: AC3 (TID 1) | aceleración PAL 24000/1001→25 sin corrección de tono, + 0.3 s de retraso | t_A=30 s: **+928.8 ms**; 150 s: **+5843.9 ms**; 270 s: **+10758.9 ms** (usar `--range 15`) |

Deriva esperada para B4 (modelo `t_A = t_B * r + d`): `r = 25025/24000 = 1.0427083` (= 25/23.976),
`d = −312.81 ms`; `suggested_ratio` debe ser 25/23.976 y el `--sync` sugerido `1:-313,25025/24000`
(o equivalente exacto).

Además, `A.mkv` pista 0 contra `A.mkv` pista 1 debe dar ~0 ms.

## Video (preview)

| Archivo | Contenido | Uso |
|---|---|---|
| `V_timecode.mkv` | H.264 640x360 23.976 fps, 120 s; cada fotograma lleva impreso su tiempo (`hh:mm:ss.mmm`) y su número de fotograma; audio AC3 de ruido | El preview en el tiempo `t` debe mostrar el primer fotograma con tiempo ≥ `t` (p. ej. t=61.5 → `00:01:01.520`, frame 1475) |
| `V_hdr10.mkv` | HEVC 10 bits 1280x720, metadatos HDR10 (bt2020 / smpte2084), 30 s, tiempo impreso | El preview no debe verse lavado: aplicar tone-mapping a SDR |

## Códecs de remux (`generate_remux_codecs.sh`)

| Archivo | Pista | Offset esperado vs `A.mkv` pista 0 |
|---|---|---|
| `C_dts_plus1000.mkv` | 0: DTS 5.1 1509 kbps (TID 1); contenido empieza 1.0 s después | **+989.33 ms**: el codificador DTS de ffmpeg agrega 512 muestras (10.667 ms) de retraso que el MKV no declara, así que lo que suena de verdad es 1000 − 10.667 |
| `C_truehd_minus250.mkv` | 0: TrueHD 5.1 (TID 1); 0.25 s de silencio al inicio | **−250 ms** |

## Cortes en audio (`generate_cuts.sh`)

`D_corte.mkv`, pista 0 (AC3, TID 0): el audio de `A.mkv` sin sus 2 primeros segundos ni el tramo de 150 a 153 s. Contra `A.mkv` pista 0: **+2000 ms** hasta 00:02:30 de A y **+5000 ms** desde 00:02:33. Se usa en `cargo test --release breaks -- --ignored`.

## Doblajes (`generate_dubs.sh`)

`E_original.mkv` y `E_doblaje_minus1350.mkv` (120 s) comparten música y efectos, pero cada uno tiene otra voz, más fuerte que lo demás. En los dos, la pista 0 es AC3 5.1 con la voz en el centro y la pista 1 es AC3 estéreo. B tiene 1,35 s de silencio al inicio: **−1350 ms** con cualquier combinación de pistas. Se usan en `cargo test --release --test measure measure_dubs -- --ignored`, que además comprueba que otra película no dé un resultado fiable.

## Subtítulos

Ejecuta `python testdata/generate_subs.py` con NumPy y FFmpeg. Si está instalado MKVToolNix se genera también el PGS comprimido con zlib. Usa `cargo test --release --test subs -- --ignored` y `cargo test --release copia_conserva_tiempos -- --ignored`.

En S_A.mkv, s:0 (SRT) y s:1 (ASS) siguen la voz de a:0, aislada en el canal central. S_B.mkv, S_cp1252.srt, S_B.ass, S_B.vtt, S_B.sup y S_pgs.mkv requieren +3700 ms. El SUP incluye órdenes de borrado que no cuentan como subtítulos. S_pal.srt requiere r = 25025/24000 y −7300 ms. S_corte.srt cambia de +2000 a +5000 ms en el silencio alrededor de 450 s.