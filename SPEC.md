# mkv-offset — especificación v1

Herramienta de escritorio en Rust (Windows y Linux x86_64) para **medir el offset** entre las pistas de audio de dos MKV
(A = referencia, normalmente el remux; B = el otro MKV del que se sacarán audios/subtítulos), cuadrándolos visualmente
sobre espectrogramas. **Nunca modifica los archivos de entrada**; con el offset medido puede crear un MKV nuevo (ver «Crear el MKV»).

Interfaz en español.

## Convención de offset (crítica, usarla en todo el código y la UI)

Para un mismo evento sonoro que ocurre en el tiempo `t_A` de la línea de tiempo del contenedor A y en `t_B` de la de B:

    offset = t_A - t_B        (en ms)

- offset **positivo** = hay que **retrasar** las pistas de B esa cantidad para que calcen con A.
- Es exactamente el valor `d` de `mkvmerge --sync TID:d` aplicado a pistas de B, y el de `ffmpeg -itsoffset <d/1000> -i B.mkv`.
- Con deriva (ver abajo) el modelo es `t_A = t_B * r + d`, que corresponde a `mkvmerge --sync TID:d,o/p` con `r = o/p`.

Los tiempos son de **la línea de tiempo del contenedor** (lo que usa mkvmerge), no "desde la primera muestra decodificada".

## Dependencias externas

- `ffprobe` y `ffmpeg` (en esta máquina: 9.1 full build). `tools.rs` los busca junto al ejecutable, luego los incluidos y por último en el PATH. Si faltan, mostrar un error claro en la UI.
- Feature `portable` (`cargo build --release --features portable`): `build.rs` comprime los tres archivos de `dist/ffmpeg/` en un flujo zstd dentro del ejecutable. `tools/included.rs` los saca una vez a `%LOCALAPPDATA%\mkv-offset\ffmpeg-<id>\` o, si no se puede, a `mkv-offset\ffmpeg-<id>\` en la carpeta temporal. Escribe en `ffmpeg-<id>.<pid>.tmp` y renombra. Se reutiliza si los tamaños coinciden; si no, se rehace. Después borra las carpetas de otros id que ningún programa abierto esté usando y los `.tmp` propios de más de una hora.
- En Linux salen de `dist/ffmpeg-linux/`, quedan ejecutables y solo van a la carpeta de datos, nunca a la temporal, que es de todos. Como ahí se puede renombrar una carpeta en uso, cada programa abierto mantiene un bloqueo compartido sobre `ffmpeg-<id>.lock`, y para borrar esa versión hace falta el exclusivo, sin esperar.
- `system.rs` reúne lo que cambia con el escritorio. Carpeta de datos: `%LOCALAPPDATA%\mkv-offset` o, en Linux, `$XDG_DATA_HOME/mkv-offset` (si es absoluta) o `~/.local/share/mkv-offset`. Idioma en Linux: la primera no vacía de `LC_ALL`, `LC_MESSAGES` y `LANG`. Enlaces y carpetas se abren ahí con `xdg-open`.
- La ventana los prepara en un hilo al abrir. `probe` deja listos los dos, así la reproducción, que inicia ffmpeg desde el hilo de la ventana, nunca espera.
- No usar librerías de decodificación en Rust puro (symphonia, etc.): los remux traen TrueHD, DTS-HD, E-AC3, que no soportan.

Crates sugeridos (versiones actuales que compilen con rustc 1.99): `eframe`/`egui`, `rfd` (diálogo de archivos),
`serde`/`serde_json`, `rustfft`, `rayon`, `anyhow`. Agregar otros solo si hace falta.

## Módulos

- `probe.rs` — `ffprobe -v error -print_format json -show_format -show_streams <archivo>`. Para cada stream de audio:
  índice global del stream (= TID de mkvmerge en MKV), índice relativo entre los audios (para `-map 0:a:N`), códec,
  perfil, canales, layout, sample rate, idioma, título, flag default, `start_time`. Duración del formato.
  Tests unitarios de parseo con un JSON de ejemplo.
- `decode.rs` — Audio mono i16 a 8000 Hz. La duración se obtiene de ffprobe (fin de pista DURATION o duración del formato). El índice de bloques parte de start_time. Cada bloque guarda hasta 80 000 muestras y 1000 columnas. Un bloque ausente se distingue del silencio y del exterior de la pista.
  Para [t0,t1), usar -copyts y -seek_timestamp 1 -ss antes de -i con -noaccurate_seek. Anclar los PTS de tramas de tamaño fijo a la rejilla de muestras del códec descontando initial_padding. En TrueHD el primer cuadro sale en la siguiente sincronización mayor (cada ~128 tramas en disco) con el PTS del primer paquete, así que se descartan 24 cuadros y se cuenta desde ahí. Como una trama (5/6 ms) dura menos que el ms de los PTS, se ajusta con `floor(pts + 0,3)` tramas: los archivos reales traen fracciones fijas de 0 a 0,6. Comprobado contra la decodificación continua en 4 películas y 120 puntos: 0 ms. La fórmula anterior suponía sincronización cada 16 tramas, como en testdata, y fallaba entre −101 y +10 ms. Contar las muestras posteriores con N. Recortar en frecuencia nativa a un segundo entero relativo al inicio, dejar como mínimo un segundo de calentamiento si hay audio y remuestrear. El segundo atrim recorta por número de muestra. La muestra i queda en t0 + i/8000.
  La referencia --full usa una decodificación continua. La prueba exact_ranges compara 57–83 s y los 26 s que terminan dos segundos antes del fin, con pico en cero dentro de ±100 muestras, RMS relativo inferior al 1 % y error espectral máximo de dos niveles.
- `spectrogram.rs` — STFT con ventana Hann de 1024, salto de 80 muestras (10 ms), magnitud en dB, mapeada a ~128 bandas
  con escala de frecuencia logarítmica entre 50 y 4000 Hz, con referencia fija de 230 en la escala logarítmica y guardada como `u8`
  (columnas × bandas). Se leen 560 muestras extra por lado para cubrir las 512 necesarias sin desfasar el salto de 80. Solo se conservan columnas centrales. Las pirámides de máximos locales se combinan por píxel. Paralelizar con rayon. Se calcula en segundo plano con progreso. Memoria objetivo para 2 h:
  PCM ~115 MB + espectrograma ~92 MB por pista.
- `align.rs` — auto-alineación y deriva (sin dependencias de UI; testeable):
  - `auto_align(a, b, centro_a, ventana, rango_busqueda, offset_actual_s) -> (offset_ms, confianza)`:
    1. Grueso: envolvente de flujo espectral (o energía) a 100 Hz sacada de los espectrogramas; correlación cruzada
       normalizada por FFT en `±rango_busqueda` (por defecto ±10 s, configurable hasta ±300 s) sobre una ventana de A
       (por defecto 60 s) centrada en `centro_a`.
    2. Fino: correlación cruzada normalizada sobre el PCM de 8 kHz en ±20 ms alrededor del candidato, ventana ~20 s,
       con interpolación parabólica para precisión sub-muestra.
    3. Confianza: valor del pico normalizado y razón pico / segundo pico (fuera de un entorno del primero).
    4. Si no llega a 0,5, prueba el método para doblajes (ver "Doblajes").
  - `drift_fit(puntos: &[(t_a_s, offset_ms)])`: regresión lineal → `r`, `d`, deriva en ms/hora, residuo máximo.
    Detectar razones conocidas (25/23.976, 24/23.976, 25/24, 30/29.97 y sus inversas) si `r` está cerca, y proponer
    `o/p` exactos (23.976 = 24000/1001).
  - Tests con señales sintéticas: retraso conocido positivo y negativo, con ruido añadido y filtrado distinto; deriva
    conocida.
- `ui.rs` / `main.rs` — la app egui.

## Interfaz

- Dos ranuras de archivo (A: video principal, se conserva; B: audio o subtítulos, se sincroniza). Cada una: botón "Abrir…", soporte de arrastrar y soltar el
  archivo sobre la ventana/ranura, y combo de pistas de audio con texto tipo
  `TID 1 · eng · truehd 7.1 48 kHz · "Título" (default)`. Cambiar de pista vuelve a decodificar.
  También aceptar argumentos: `mkv-offset A.mkv B.mkv`.
- Vista inicial configurable de 45 s. Con hasta 180 s visibles se solicitan los bloques pendientes de A y de B en t_A − offset. Ir a vuelve a una vista corta. Para vistas mayores se ofrece Analizar vista o Analizar todo. Las franjas identifican audio pendiente.
- Una decodificación de análisis simultánea por ruta. En cada cuadro se recalculan las prioridades en orden de autoalineado, vista actual, vista solicitada y barrido completo cancelable. Mostrar el avance por pista y, al pasar el puntero, el intervalo activo. Cambiar archivo o pista cancela el proceso anterior.
- Antes de alinear, pedir la ventana de A y la de B centrada según el desfase, ampliada por el rango, las relaciones de velocidad, interpolación y margen fino. Si faltan bloques, devolver error antes de correlacionar.
- Área principal: **dos carriles de audio apilados** (A arriba, B abajo) con reglas independientes hh:mm:ss.mmm encima de cada carril. B se dibuja desplazado por el offset actual (el evento de B en `t_B` aparece en
  `t_B + offset`).
  - Rueda del mouse: zoom centrado en el cursor (desde la película entera hasta ~0.5 s visibles).
  - Arrastrar sobre A (o con botón derecho/medio en cualquier lado): desplazar la vista.
  - **Arrastrar sobre B con botón izquierdo: cambia el offset.**
  - Un aviso sobre cada carril lo explica hasta que se arrastra por primera vez (`"arrastrado":[true,false]` en `ajustes.json`). El de B tampoco sale con un offset distinto de 0.
  - Línea de cursor vertical que cruza ambos carriles mostrando ambos tiempos.
  - Con zoom alto (menos de ~3 s visibles) superponer la forma de onda (envolvente min/max) sobre cada espectrograma
    para precisión de milisegundos.
  - Textura generada solo para el rango visible al ancho en píxeles del área (máximo de las columnas que caen en cada
    píxel); regenerar solo cuando cambien vista, offset, datos o tema. Mapa de color según el tema (ver «Temas»).
- Controles de offset: campo numérico en ms editable, botones ±1 ms, ±10 ms, ±100 ms y ±1 fotograma (fps seleccionable:
  23.976, 24, 25, 29.97), teclas ←/→ (1 ms), Shift (10 ms), Ctrl (1 fotograma). Botón "0".
- **Auto-alinear**: usa el centro de la vista como `centro_a`; parámetros ventana y rango de búsqueda. Corre en un
  hilo, muestra resultado y confianza, y aplica el offset (deshacible con Deshacer o Ctrl+Z; ver el historial del offset).
  Con confianza < 0,12 (`cuts::LOW`) no mueve B y lo avisa.
- **Puntos de medición**: botón "Fijar punto" guarda (tiempo A del centro de la vista, offset actual, confianza si
  vino del auto). Tabla con borrar y "ir a". Con ≥2 puntos mostrar `drift_fit`: si la deriva es despreciable
  (residuos < 5 ms y |r−1| < 1e-5) decir "offset constante"; si no, advertir que un offset fijo no basta y mostrar el
  modelo.
- **Resultado** (panel con botones "Copiar"):
  - `Offset: +1234 ms (retrasar B)` / `-800 ms (adelantar B)`.
  - `mkvmerge … --sync <TID_B>:<d> B.mkv` (y con deriva `--sync <TID_B>:<d>,<o>/<p>`), donde TID_B es el de la pista de
    B elegida; nota de que el mismo valor sirve para cualquier pista de B (audios y subtítulos).
  - `ffmpeg -itsoffset <d en s> -i B.mkv`.

### Disposición

- Ningún control cambia de lugar ni de tamaño por un cambio de estado. Medidas y celdas fijas en `layout.rs`; lo que no cabe se trunca y se lee completo al pasar el puntero.
- Ventana mínima 1100×680. La columna izquierda tiene 10 px de margen y filas de hasta 840 px; el panel de video le deja siempre ese ancho.
- De arriba abajo: A y B (mismas columnas; la última es el estado: duración, avance o error), vista, análisis, línea de tiempo, reproducción, offset (botones simétricos alrededor del valor, que queda bajo la línea central), medición, avisos, resultados y Crear MKV. La línea de tiempo toma el alto que sobra (mínimo 176 px); lo de abajo mide siempre lo mismo.
- Resultados: a la izquierda los puntos, a la derecha el offset, el veredicto y los comandos. La lista y el veredicto tienen su propio desplazamiento.
- El video reserva un recuadro con su proporción (16:9 si no hay) y una línea debajo. El aviso va dentro del recuadro.
- La ventana Crear MKV mide 694×540, menos si no cabe, con el pie siempre abajo. Las tablas de A y de B tienen las mismas columnas. Al terminar, su botón principal es Aceptar.
- La barra de abajo: Crear MKV a la izquierda (mientras se crea uno, su avance) y Nuevo siempre a la derecha. Nuevo cierra A y B y deja todo como recién abierto, salvo la vista y los ajustes; no cancela un MKV en curso.
- El icono sale de `assets/icon.py`: la misma onda en A y en B, con B corrida. Bajo 32 px son dos bloques.
- El panel de video tiene dos filas fijas fuera de su desplazamiento: arriba, el título y el botón del tema; al pie, el idioma, la versión y el link a GitHub. Ambos llegan al margen derecho del panel.
- `nada_se_mueve` (`ui.rs`) compara la posición de los controles entre estados y entre temas.

### Temas

- `theme.rs`: una `Palette` por tema, con los colores nombrados por función. Se obtiene del tema activo con `palette(ui)`; no hay colores sueltos en la interfaz.
- Claro al abrir, sin mirar el tema de Windows. Lo elegido va a `%LOCALAPPDATA%\mkv-offset\ajustes.json`, `{"oscuro":true,"idioma":"es","arrastrado":[true,false]}`, escrito aparte y renombrado. Si falta, está dañado o no se puede escribir: claro y sin avisar. La barra de título sigue al tema.
- Idioma: español o inglés (`"idioma":"es|en"`), también en la línea de comandos y en los avisos de mkvmerge (`--ui-language`). Mientras no se elija, el de Windows: español si lo está en cualquier variante; si no, inglés. Lo ya medido o avisado se guarda en los dos idiomas y cambia con él, también en `mediciones.json`.
- Todo texto de color llega a contraste 4,5:1 sobre los fondos donde aparece (`contraste`). La letra A o B lleva en claro un recuadro del color del carril, porque detrás puede estar lo más oscuro del espectrograma.
- Espectrograma: magma en oscuro. En claro, del color del carril (silencio) a morado casi negro (fuerte), con luminosidad siempre decreciente.
- No cambian con el tema la imagen del video, el subtítulo dibujado encima ni el aviso sobre la imagen.
- El link lo abre `follow_links` con ShellExecute o `xdg-open`, sin la feature `links` de eframe (28 paquetes más). **Copiar** sí necesita la feature `clipboard`: sin ella el texto no sale del programa.

### Vistas de los carriles

El selector **Vista** y la tecla **V** sin foco cambian ambos carriles en orden Espectrograma, Onda y Transitorios. Todos conservan las franjas de análisis pendiente y las mismas interacciones. Espectrograma es la vista inicial y mantiene su paleta y la onda para ventanas menores de 3 s.

- Onda usa extremos tenues y RMS intenso por píxel. Solo aquí se activa la elección entre dB (inicial, simétrico desde −60 dBFS en el centro hasta 0 dBFS en los bordes) y Lineal. Con hasta cuatro muestras por píxel se conectan las muestras.
- Transitorios suma los incrementos positivos de las 128 bandas u8 entre columnas consecutivas de 10 ms. Sin vecino anterior, la primera columna vale cero. Al completarse la pareja se actualiza el borde. Se dibujan barras con el máximo por píxel dividido por el máximo visible analizado del carril, con denominador mínimo de 512.
- En ambas vistas nuevas, **Superponer** añade el contorno semitransparente del otro carril. A y B usan los colores `a` y `b` de la paleta. En el tiempo T de A se consulta B en T − offset_ms/1000.
- El hilo de análisis resume cada grupo de 80 muestras y construye una pirámide ×4 de mínimos, máximos, sumas de cuadrados y máximos de flujo. El RMS se calcula al final con el número real de muestras. Los extremos parciales se consultan en PCM.
- Cada carril guarda textura y contorno por inicio local, duración visible, ancho físico, opciones de vista y tema. Un tramo recibido invalida ambos recursos de su pista. La composición posterior usa el contorno actualizado del vecino sin regenerar la textura base del otro carril.

## Modo sin interfaz (para pruebas automáticas)

`mkv-offset measure <A.mkv> <pistaA> <B.mkv> <pistaB> --at <s> [--at <s> ...] [--window 60] [--range 10] [--full]`

`pistaA`/`pistaB` = índice relativo de audio (0, 1, …). Agrupa los bloques contiguos requeridos por los puntos. --full procesa ambas pistas enteras. decode_s mide la carga, incluidos sondeo y espectrograma, antes de correlacionar. Ejecuta `auto_align` en cada `--at`
(tiempo de A, segundos), y luego `drift_fit` si hay ≥2. Imprime JSON en stdout:
`{"decode_s":..,"points":[{"at_s":..,"offset_ms":..,"confidence":..}],"drift":{"r":..,"d_ms":..,"ms_per_hour":..,"suggested_ratio":"25/23.976"|null}|null}`.
Debe compartir exactamente el mismo código de `probe`/`decode`/`spectrogram`/`align` que la GUI.

## Reproducción y reglas

- Dibujar marcas en múltiplos enteros del intervalo elegido según zoom y ancho (milisegundos, segundos, minutos u horas). Cada cuadrícula queda limitada al carril correspondiente. La regla B toma como origen izquierdo el de A menos offset_ms/1000. El cabezal común permanece centrado.
- Reproducir/Pausa y Espacio sin foco alternan desde el centro. Suena ofrece A, B, A izq. + B der. y Mezcla A+B. En comparación lateral promediar los canales de cada pista. En mezcla promediar las dos pistas por canal antes de aplicar el volumen.
- CPAL usa la salida predeterminada. Cada pista tiene un lector ffmpeg estéreo float32 a la tasa del dispositivo. Compartir con load_range la búsqueda absoluta, la reconstrucción del origen de trama y el recorte por muestra. A empieza en t y B en t − offset_ms/1000. Rellenar con silencio fuera de cada pista.
- Esperar 250 ms de audio por pista al arrancar o tras agotar un búfer. Mostrar Cargando… y emitir silencio sin consumir contenido si falta una pista pendiente. El reloj cuenta tramas entregadas al dispositivo descontando la latencia informada por CPAL y los intervalos de espera.
- Navegar reinicia ambos lectores. Un cambio de offset suspende el consumo conjunto y reinicia solo B tras 150 ms de estabilidad desde la próxima muestra pendiente de A. Pausar, cerrar o cambiar de archivo o pista destruye los procesos. La reproducción no reserva rutas de análisis. Sus procesos usan prioridad normal.
- Video de reproducción: ffmpeg continuo con `-threads 0 -skip_loop_filter all -filter_threads 0`, escala `fast_bilinear` al ancho del panel y tonemapping HDR de video.rs. Se muestra el mayor pts ≤ reloj y se descartan los vencidos. `Presentation` busca de nuevo solo si el decodificador está sin cuadros pendientes, con atraso > 1,5 s sostenido 3 s y como mucho una vez cada 5 s. En pausa se conserva el último cuadro y el proceso. Sin hover, un decodificador cebado en el centro (debounce 120 ms) da la vista previa exacta, y Reproducir lo reutiliza si la posición no cambió. Medido con HEVC 4K Main10 a 47,95 fps en un Ryzen 9 5900HX: 0 re-búsquedas y 16–30 ms de atraso medio en 10 s, incluso con los dos audios decodificando (`playbench`).
- Video continuo de A y opcionalmente B al ancho del panel, con el mismo tratamiento HDR que la captura. Emparejar RGBA con PTS originales y mostrar el último cuadro disponible que no exceda el reloj local. Descartar cuadros vencidos y volver a buscar si el decodificador pierde terreno. En pausa volver a la captura exacta.
- Pruebas ignoradas a 48 kHz sobre 147,5–152,5 s de A y el intervalo desplazado de B. Tolerancias de 48 muestras entre pistas y una muestra a 8 kHz frente a load_range. Para B4 medir localmente en 150 s y compensar la velocidad PAL solo en la correlación larga. Verificar PTS crecientes de V_timecode desde 61,5 s por al menos dos segundos.

## Lectura rápida del audio

- `lean.rs`: abre el MKV, elige con Cues el clúster anterior al punto de búsqueda y manda a ffmpeg por stdin un Matroska mínimo: cabecera, Info, el TrackEntry y los bloques de esa pista, copiados tal cual (lacing y ContentEncoding incluidos). El video se salta sin leerlo.
- 8 clústeres a la vez con lecturas de 32 KB. En serie, saltar cada fotograma costaría una espera de red y no ganaría nada.
- La usan el análisis, la comparación con la voz y la reproducción (con el bucle). Mismos filtros y mismas muestras que `aligned` sobre el archivo. En AC-3 y E-AC-3 se descarta el primer cuadro, que ffmpeg recorta al abrir un flujo.
- Vuelta al método anterior, sin aviso: sin Cues, estructura inesperada, códec fuera de AC-3, E-AC-3, DTS, TrueHD, AAC y FLAC, audio que empieza tarde o menos muestras de las pedidas. En reproducción, el relevo sigue desde la primera muestra que falta.
- Medido con tramos de 10 s en NVMe (mediana de 7, método anterior → rápido): TrueHD 290 → 202 ms y 123 → 23 MB; AC-3 173 → 112 ms y 126 → 24 MB; E-AC-3 125 → 98 ms y 50 → 24 MB. Con red simulada a 110 MB/s, frente a leer el tramo seguido: a 0,5 ms por lectura, TrueHD 1738 → 288 ms y E-AC-3 770 → 246 ms; a 2 ms, 1859 → 493 y 878 → 380 ms. Sin medir en una red real ni en discos mecánicos.
- `mkv-offset leanbench <mkv> <pista> <segundos> actual,32:8:0 <t>…` repite la medición; `comparar` en lugar de los modos compara muestra a muestra con el método anterior.

## Repetir un tramo

- R sin foco o el botón. `Loop` = centro, duración (1–10 s, inicial 3) y shift. Se envía en cada cuadro a `Backend::repeat`.
- `Tape`: audio estéreo decodificado del tramo más 4 s por lado, a la tasa del dispositivo, uno por pista. Los índices cuentan desde el cero de cada archivo. Se pide otro cuando queda menos de 1 s de margen, y el viejo sigue sonando hasta que llega. Una lectura que ya no cubre el tramo actual se descarta. Si la pista de B aparece durante el bucle, se lee.
- Mover B solo cambia de dónde lee B: no toca A ni la fase. Fundido de 5 ms al mover y en la costura.
- Solo hay espera conjunta al empezar o al mover el centro o la duración fuera de lo decodificado. Si falta B, B calla.
- El centro no cambia durante el bucle. El cabezal es `Transport::looping`, con la latencia del dispositivo descontada. El video queda en el fotograma del centro.

## Mediciones guardadas

- `memory.rs`: `%LOCALAPPDATA%\mkv-offset\mediciones.json`, `{"version":1,"pares":[…]}`, del más reciente al más antiguo, máximo 200. Clave: ruta absoluta en minúsculas, tamaño y fecha en ms de ambos archivos.
- Un hilo lee y escribe en orden. Escritura en un temporal de la misma carpeta, `sync_all` y renombrado. Leer, cambiar y escribir va dentro de un bloqueo (`mediciones.lock`), para que dos ventanas no se pisen. Si el archivo existe pero no se puede leer, no se escribe. JSON dañado: se aparta. Entrada ilegible: se salta.
- `recall.rs`: consulta una vez por par abierto, no al cambiar de pista. No pisa una medición ya empezada. Guarda cuando el offset se asienta, antes de abrir otro archivo y al cerrar, aunque la consulta no haya respondido. Deshacer un Descartar devuelve también los puntos; los pasos de Medir toda la película también llevan sus puntos y su veredicto (`film`), que se guarda con ellos; los demás son solo del offset. Offset 0 sin puntos no se guarda y, si había algo recuperado, lo borra.
- Lo recuperado no inicia una búsqueda de cortes por su cuenta: muestra el aviso guardado o un botón.

## Doblajes

Entre idiomas la voz es distinta y domina la mezcla; la música y los efectos son comunes. `auto_align` prueba siempre el método de siempre. Con confianza ≥ 0,5 devuelve eso mismo, sin hacer nada más: el mismo idioma da resultados y tiempos idénticos. Si no:

1. Mismo PCM mono de 8 kHz ya cargado. No hacen falta canales aparte: quitar el centro o usar L−R acertó casi igual con ventanas de 40 s o más (L−R gana con 20 s o menos), y costaría memoria y lectura en todas las pistas.
2. Se iguala el espectro (potencia suavizada ±5 Hz, banda de 60 a 3700 Hz) y luego el nivel (RMS de 0,1 s), para que la voz deje de tapar lo demás.
3. Correlación normalizada en todo el rango por solapar-guardar, con ventana de hasta 120 s. Primero a la misma velocidad; si no destaca, a las siete, en paralelo.
4. La confianza sale de la altura del pico frente al ruido de los demás desfases (en unidades de lo que daría el azar) y de su ventaja sobre el rival a más de 50 ms. Tope 0,95. Está calibrada para que 0,12 siga separando lo fiable de lo que no lo es.
5. Gana el resultado con más confianza. Si gana el de siempre y el nuevo no lo confirma (< 5 ms), se limita a 0,1.

Medido en 50 pares de pistas de 26 archivos, 6 puntos cada uno, ventana 60 s y rango ±10 s. "Bien" = confianza ≥ 0,12 y a ≤ 2 ms del valor de referencia, obtenido aparte con L−R y sin el centro; en Sin oxígeno se admite todo el margen en que varía la película. "Mal" = confianza ≥ 0,12 y fuera de ese margen. El resto quedó como dudoso.

| Película | Idiomas | Puntos | Antes: bien · mal | Ahora: bien · mal | Confianza mediana |
|---|---|---|---|---|---|
| Friendship | eng, ita | 6 | 2 · 0 | 6 · 0 | 0,95 |
| Im Still Here | fre, por, spa | 12 | 7 · 0 | 12 · 0 | 0,95 |
| KPop Demon Hunters | eng, fre, ger, rus, spa, ukr | 42 | 19 · 0 | 42 · 0 | 0,93 |
| Bring Her Back | cze, eng, spa | 18 | 10 · 2 | 18 · 0 | 0,95 |
| Magazine Dreams | eng, rus | 6 | 6 · 0 | 6 · 0 | 0,95 |
| The Legend of Ochi | eng, spa, ukr | 24 | 18 · 2 | 24 · 0 | 0,88 |
| The Alto Knights | chi, cze, eng, fre, rus, spa, tha | 78 | 39 · 4 | 78 · 0 | 0,90 |
| Black Bag | eng, ita | 18 | 11 · 0 | 18 · 0 | 0,95 |
| La última obra | eng, spa | 6 | 4 · 0 | 6 · 0 | 0,95 |
| Lilo & Stitch | eng, fre, spa | 12 | 7 · 0 | 12 · 0 | 0,95 |
| Materialistas | eng, spa | 6 | 3 · 0 | 6 · 0 | 0,93 |
| Mi única familia | eng, spa | 6 | 2 · 0 | 6 · 0 | 0,63 |
| Presence | eng, spa | 6 | 1 · 0 | 5 · 0 | 0,85 |
| Sin oxígeno | eng, spa | 6 | 2 · 0 | 3 · 0 | 0,45 |
| Sinners | eng, fre, ita, spa | 42 | 30 · 3 | 42 · 0 | 0,95 |
| The Brutalist | eng, spa | 6 | 1 · 1 | 4 · 2 | 0,93 |
| Dune: Part Three (TS) | eng, pol | 6 | 5 · 0 | 6 · 0 | 0,87 |
| **Total doblajes** | | **300** | **167 · 12** | **294 · 2** | |

- Mismo idioma (12 pares, 72 puntos): idénticos, confianza 0,57–0,96. Películas distintas: antes y ahora ≤ 0,013.
- Rango ±60 s (8 pares, 48 puntos): 48 bien, 0 mal; sin relación ≤ 0,015. Ventana de 30 s (10 pares, 60 puntos): 56 bien y 2 mal, con confianza 0,12 y 0,15 y a 7 y 22 ms. Con ventanas cortas, una confianza de 12–20 % merece otra medida.
- Los 2 "mal" son de The Brutalist y se apartan 2,8 ms: ese doblaje tiene la música con dos desfases y se elige el otro.
- Sin oxígeno: mezcla con varios desfases (de −20 a +2 ms); la mitad de los puntos queda dudosa.
- Dune: Part Three es una copia de mala calidad: solo sirve como caso difícil.
- Tiempo de `auto_align` por punto (ventana 60 s): mismo idioma 0,2 s, igual que antes; doblaje claro 0,2 → 0,6 s; difícil o sin relación 0,2 → 1,5 s. Con ±300 s: 0,4 → 1,7 s y 0,4 → 9,5 s. Memoria pasajera: hasta 170 MB, y 430 MB con ±300 s. Abrir, desplazarse y analizar no cambian.

## Cortes en audio

- `cuts.rs`, sin dependencias de UI. Hay sospecha si dos puntos vecinos fiables difieren ≥ 40 ms y `drift_fit` no da una razón conocida con residuo < 20 ms.
- Confianza mínima 0,12. Medido con películas reales: mismo idioma ≥ 0,55; películas distintas ≤ 0,013; entre doblajes, 296 de 300 puntos la superan (ver "Doblajes").
- Bisección con `auto_align` (ventana 30 s, rango = media diferencia + 2 s) hasta 20 s. Un offset intermedio divide la búsqueda (varios cortes), salvo que dos medidas caigan sobre la recta: entonces es velocidad.
- Una ventana que pisa el corte acierta el lado, pero su offset sale unos ms corrido con menos confianza: se conserva el anterior.
- Ubicación final: correlación de 1 s cada 0,25 s con ambos offsets, y el punto que mejor separa uno del otro. Si A trae una escena de más, el comienzo de ese hueco. Si la separación no es clara: con más de 20 s de duda no se afirma un corte; con menos, se da la mitad y el aviso dice "minuto aproximado".
- El hueco tiene dos extremos, y el final menos lo que le falta a B debe dar el mismo comienzo. Se usa el punto medio, y si difieren más de 1,5 s se da como aproximado.
- Entre doblajes se intenta primero con el PCM tal cual y, si queda dudoso, con el espectro y el nivel igualados (`align::flatten`). Medido con 10 min de 8 películas reales y un tramo quitado al doblaje: los offsets salen bien en las 8; el minuto es exacto (≤ 0,3 s) y seguro en 3, y aproximado en 5, con hasta 4,7 s de error. Con el mismo idioma, 7 de 8 a ≤ 0,5 s y seguros. La lista se armó para esta medición y no está en el repositorio.
- Solo se comprueban los puntos manuales vecinos de un cambio.
- `breaks.rs`: decide cuándo buscar, reserva cada archivo tramo a tramo como la vista y entrega los bloques leídos a los carriles.

## Medir toda la película

- `survey.rs`, sin dependencias de UI. `run(audio, load, control, offset)` devuelve los puntos fiables y un veredicto. Mide solo con `align::auto_align` y `align::needed`, ventana de 30 s, y usa la confianza mínima de `cuts.rs`.
- 10 puntos entre el 5 y el 88 % del tramo común (menos si es corto; con menos de 3 no se mide).
- Primer punto: 4 lugares con rango 10 s + 4,5 % del tiempo transcurrido (cubre PAL desde el comienzo) y 3 con ±300 s. Un segundo punto a 60 s distingue las velocidades conocidas. Los demás parten del punto fiable más cercano con esa velocidad y ±3 s.
- Un punto que falla se reintenta 40 s después y 40 s antes (en un video corto, la mitad de la separación entre puntos), salvo que caiga a menos de 24 s de otro ya medido: sería contar lo mismo dos veces. El rango crece a ±30 y ±90 s, salvo entre dos vecinos que coinciden. Si falla un extremo entero, se prueba ahí con ±300 s.
- Un punto que difiere no se descarta por eso. Solo se aparta si está solo, a 25 s, a ambos lados, vale el offset de la mayoría y el suyo no se confirma con dos ventanas de 15 s.
- Veredicto: fijo si todos quedan a menos de 20 ms de la mediana, o a menos de 40 ms si la recta no explica más puntos que ella (entre doblajes, un par de puntos flojos inventaría una velocidad); velocidad si `drift_fit` deja menos de 20 ms; si no, `Finder`. El offset de cada parte sale de los puntos cuya ventana no pisa el corte.
- «Seguro» exige que coincidan 5 o más, que sean más de la mitad y que lleguen a los dos extremos. Si no es seguro y lo que coincide cubre menos de la mitad del recorrido, no se propone nada: dos películas distintas pueden compartir la introducción. Una escena de minutos que falta deja un extremo sin coincidir: no puede pasar por offset fijo.
- Lee unos 1000 s de audio en total (entre 0,6 y 1,8 GB del disco) si todo coincide; de 1500 a 3800 s entre doblajes y 2800 s si nada coincide. Lo lento es decodificar TrueHD.
- A y B se leen a la vez, hasta 50 s por proceso, y cada punto se correlaciona mientras se lee el siguiente. Un proceso que pasa 60 s sin avanzar se corta: en una descarga incompleta ffmpeg recorrería decenas de GB vacíos.
- `sweep.rs`: el hilo, el avance y el resultado. Antes de tomar el turno de un archivo espera si a la vista, a Auto-alinear o a «Analizar vista» les falta algo de él. La marca caduca a los 300 ms, porque una ventana minimizada no se redibuja. El resultado espera a que se suelte el botón del ratón: arrastrar B también mueve el offset.
- Cancelar retoma la búsqueda de cortes que hubiera en curso. Aplicar es un paso del historial aunque el offset no cambie. Cada paso guarda puntos, cortes y veredicto, y al deshacer o rehacer se intercambian con los actuales.
- En `cuts.rs`, si A trae más de 30 s que B no tiene, el corte se acota por fuera de esa escena: dentro de ella nada coincide.

## Subtítulos

- `mkv.rs`: lee solo cabecera, Tracks, Cues y los bloques de la pista. Si falta el índice o algo no cuadra, `subs.rs` copia la pista con ffmpeg a un temporal y lo lee igual.
- `subs.rs`: parsers externos (UTF-8, UTF-16, Windows-1252), `align` (subtítulo contra subtítulo, con cortes) y `align_speech` (contra la voz: canal central si existe, energía 250–3800 Hz a 50 Hz).
- `captions.rs`: selector, carril, texto sobre el video, medición y comandos. `Measure::r` es siempre una razón conocida.
- Confianza < 20 %: no se aplica. < 35 %: se aplica con aviso.
- Medido con 9 películas reales: pares correctos ≥ 0,28; películas distintas ≤ 0,11.
- Los cortes solo se buscan con velocidad igual (r = 1).

## Preview de video

- El panel derecho redimensionable **Video A** comienza en 420 px. En pausa, T es el tiempo del puntero sobre cualquiera de los carriles o, fuera de ellos, Centro A. Los botones « 1 fot. y 1 fot. » desplazan el centro en ±1/r_frame_rate de A. La casilla **Mostrar también B** solo se habilita con video en B y pide T − offset_ms/1000.
- `probe.rs` selecciona el primer video sin disposición attached_pic y guarda índice global y relativo de video, códec, dimensiones, SAR, r_frame_rate racional, transferencia e inicio. El panel informa de la ausencia de video y de errores sin interrumpir el audio.
- `video::grab(path, video, t, width)` entrega RGBA, dimensiones, PTS real del primer fotograma con PTS ≥ t en el contenedor y flags HDR y tonemapped. Usar búsqueda rápida antes de la entrada con marcas absolutas, un único fotograma y límite de 10 s. Corregir SAR y redondear el alto a un número par. Para PQ o HLG, escalar antes de convertir a SDR BT.709 con zscale y Hable. Si falla, reintentar sin conversión y advertirlo.
- Mostrar hh:mm:ss.mmm del fotograma y número aproximado desde cero. Esperar 120 ms de estabilidad antes de extraer en segundo plano. Mantener una extracción por archivo, descartar respuestas obsoletas y conservar la imagen anterior con indicador. Caché LRU de 48 fotogramas por archivo y actualización de textura solo al recibir una imagen nueva.
- `mkv-offset frame archivo t_segundos salida.ppm [--width 640]` comparte grab y entrega PPM P6 y JSON con t, pts, w, h, hdr y tonemapped. Verificar con pruebas ignoradas sobre V_timecode a 0, 10, 61.5 y 119 s y sobre V_hdr10 con conversión efectiva.

## Crear el MKV

`remux.rs` (lógica y CLI), `remux/judge.rs` (qué se permite según la medición) y `remux_view.rs` (vista). Usa `mkvmerge`, sin shell.

- **Contenido:** lo de A con sus marcas, salvo los audios y subtítulos que se quiten (`Plan::without`, `--drop` en la CLI), más las pistas elegidas de B con `--sync TID:d` (o `TID:d,o/p` en subtítulos con otra velocidad). El TID sale de `mkvmerge -J`.
- **Escritura:** nunca sobre A, B ni un archivo existente, comparando identidades reales. Se comprueba el espacio, se escribe en un `.tmp` propio en la carpeta de destino y se renombra sin reemplazar. Al cancelar, fallar o cerrar se borra solo ese temporal.
- **Resultado:** código 0 es correcto; 1 vale solo si mkvmerge llegó al 100 % y explicó la advertencia, que se muestra; el resto es error.
- **Se bloquea** con cortes y mientras se buscan. Con otra velocidad se bloquea solo el audio.
- **Se pide confirmar** sin medición, con poca confianza, con un offset a mano o distinto de los puntos, y si el archivo nuevo quedaría sin audio.
- **Proceso:** prioridad baja y dentro de un Job Object, para que mkvmerge no sobreviva al programa.

En Linux (`remux/linux.rs`, con las mismas funciones que `remux/windows.rs`):

- **No reemplazar:** `renameat2` con `RENAME_NOREPLACE`. Si el sistema de archivos no lo admite, `link` y luego borrar el temporal. Si tampoco se puede, error: nunca un `rename` normal.
- **Temporal:** `O_EXCL` y permisos según umask. Queda abierto hasta el final, para que su inodo no pase a otro archivo, y antes de publicar o borrar se comparan dispositivo e inodo sin seguir enlaces. Linux no deja comprobar y renombrar en un solo paso: queda un instante entre ambos. mkvmerge escribe sobre el mismo inodo (comprobado con la versión 92).
- **mkvmerge no sobrevive:** `PR_SET_PDEATHSIG` con SIGKILL y, después, comparar `getppid` por si el programa ya había muerto. Actúa al terminar el hilo que lo inició, que por eso es el mismo que lo espera.
- **SIGINT, SIGTERM y SIGHUP:** el manejador solo avisa a un hilo, que cancela, espera hasta 4 s y termina el proceso con esa señal. Si venía ignorada (`nohup`), sigue así. mkvmerge va en su propio grupo: Ctrl+C no le llega directo.
- **Espacio y prioridad:** `statvfs`, lo disponible para un usuario normal; nice 10.
- **Nombres:** solo son inválidos vacío, `.`, `..`, `/` y los caracteres de control. Máximo 255 bytes.
- **Idioma y tildes:** si la configuración regional no existe o no es UTF-8, mkvmerge corta los nombres en la primera tilde: se inicia con `LC_ALL=C.UTF-8`. `--ui-language` usa el código que aparezca en su propia lista (`es` o `es_ES`); si no hay ninguno, se omite.

El sonido avisa por la misma vía lo grave y lo pasajero (`passing` en `playback.rs`): un microcorte, otro dispositivo o no tener prioridad no detienen la reproducción, salvo que pase un segundo sin que el dispositivo pida más datos. En Linux el hilo de audio solo termina si falta el dispositivo, así que ahí también se toleran los errores sin clasificar.

Error medido entre el offset pedido y el del archivo creado (`tests/remux_sync.rs`, offsets de −1234 a +2500 ms):

| Pista de B | Error máximo |
|---|---|
| AC-3 | 0,02 ms |
| E-AC-3 | 0,10 ms |
| DTS | 0,34 ms |
| TrueHD | 0,33 ms |
| FLAC | 0,43 ms |
| AAC | 0,67 ms |
| Subtítulos | 0,01 ms |

## No incluido en v1

Convertir audio al crear el MKV: con otra velocidad se muestra el comando de FFmpeg.

## testdata/ (ya generado; no modificar)

Ver `testdata/README.md` para la lista de archivos y los offsets esperados. La tolerancia aceptable es ±2 ms.

## Criterios de terminado

- `cargo build --release` sin errores ni warnings; `cargo clippy` limpio; `cargo test` pasa.
- `mkv-offset measure` sobre cada caso de `testdata/README.md` da el offset esperado dentro de ±2 ms (y la deriva
  esperada en el caso de deriva).
- La GUI abre, carga los dos archivos, muestra los espectrogramas y permite arrastrar B.
- `README.md` presenta el programa en inglés y `docs/manual.es.md` es el manual completo en español.
