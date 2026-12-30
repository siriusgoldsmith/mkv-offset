# mkv-offset: manual en español

[English overview](../README.md)

Medidor de sincronización para Windows y Linux (beta). En Linux, `mkv-offset.exe` es `mkv-offset` y `%LOCALAPPDATA%` es `~/.local/share`. Requiere Rust 1.99.1 para compilar y `ffmpeg` y `ffprobe` en el PATH para leer audio y video (la [versión portable](#versión-portable) ya los trae). Con MKVToolNix instalado también crea el MKV final. Nunca modifica los archivos que abres.

```powershell
cargo build --release
.\target\release\mkv-offset.exe A.mkv B.mkv
.\target\release\mkv-offset.exe measure A.mkv 0 B.mkv 0 --at 30 --at 150 --at 270 --window 60 --range 15
```

En `measure`, las pistas se numeran desde 0 contando solo audio. Los tiempos de A, la ventana y el rango se expresan en segundos. La salida es JSON. Sin opciones, la ventana es de 60 s y la búsqueda de ±10 s (máximo ±300 s).

**Offset = t_A − t_B**, en milisegundos del contenedor. Un valor positivo retrasa B y uno negativo lo adelanta. Por ejemplo, +2500 equivale a `--sync 1:2500` para el TID 1 de B.

### La ventana

Los controles no cambian de lugar: lo que no corresponde al momento se ve desactivado, y los mensajes de la medición salen siempre en la misma línea, bajo **Centro A**. Si un texto no cabe, pasa el puntero para leerlo completo. El tamaño mínimo es 1100×680; al agrandarla crece la línea de tiempo.

Se abre en modo claro. El botón **Modo oscuro**, arriba a la derecha, cambia el tema, y el programa recuerda lo elegido en `%LOCALAPPDATA%\mkv-offset\ajustes.json`. Abajo a la derecha, **GitHub** abre la página del autor. A su lado están la versión, que también escribe `mkv-offset --version`, y el idioma, **Español** o **English**: la primera vez se usa el del sistema, y después se recuerda igual que el tema. La línea de comandos usa el mismo idioma.

### Reglas y reproducción

La regla superior indica el tiempo de A. La franja entre los carriles indica el de B. Cada cuadrícula termina en su propio carril. Al arrastrar B, sus marcas se desplazan con la onda. El cursor muestra ambos tiempos y la línea central es el cabezal. Con un offset de −9433,43 ms, cuando A marca 10 s, B marca 19,43343 s.

Pulsa **Reproducir** o **Espacio** para empezar en el centro. **Pausa** o **Espacio** conservan la posición. El atajo funciona cuando ningún control tiene el foco. Para buscar durante la escucha, arrastra A, usa la rueda o elige **Ir a**. Al ajustar el offset con el ratón, los botones o las flechas, la app espera 150 ms desde el último cambio y vuelve a abrir solo B.

**Repetir tramo** (tecla **R**) reproduce en bucle unos segundos alrededor del centro: 3 s, ajustable de 1 a 10 s al lado del botón. La vista queda quieta y una línea gruesa recorre el tramo marcado. El audio ya decodificado se reutiliza en cada vuelta, así que puedes arrastrar B, usar los botones o las flechas y el cambio se oye al momento, sin que A se corte. Si mueves B más de unos 3 s de golpe, B calla un instante mientras se lee la parte nueva y A sigue. Al mover el centro, el tramo lo sigue. Vuelve a pulsar **R**, **Espacio** o **Pausa** para detenerlo. Funciona con las cuatro opciones de **Suena** y con subtítulos en B. El video muestra el fotograma del centro mientras se repite.

En **Suena**, elige **A** o **B** para escuchar una pista en estéreo, **A izq. + B der.** para comparar con auriculares o **Mezcla A+B** para oírlas juntas. **Volumen** afecta a la salida de la app. Una pista ausente o fuera de su intervalo aporta silencio. Se usa la salida estéreo predeterminada del sistema. Si aparece **Cargando…**, ambas pistas esperan a que haya suficiente audio para avanzar juntas.

Durante la reproducción, el video sigue al cabezal: si el decodificador se atrasa, descarta cuadros vencidos y muestra el más reciente, sin reiniciar ffmpeg. Solo vuelve a buscar si el atraso supera 1,5 s durante 3 s. **Mostrar también B** añade el video de B con el offset actual. Al pausar queda el último cuadro mostrado y el decodificador queda listo en esa posición, así que Reproducir continúa al instante. Si mueves la posición en pausa, se reabre allí y su primer cuadro es la vista previa exacta. El hover sobre los carriles sigue usando la captura precisa descrita abajo.

**Deshacer** (Ctrl+Z) y **Rehacer** (Ctrl+Y o Ctrl+Mayús+Z) recorren el historial del offset de B. Cada arrastre, ráfaga de clics o de flechas, auto-alinear o "Ir a" cuenta como un paso. Los atajos funcionan cuando ningún campo tiene el foco; dentro del campo de offset, Ctrl+Z deshace el texto.

### Crear el MKV

Con el offset ya medido, **Crear MKV…** guarda un archivo nuevo con las pistas que elijas de A y de B, las de B ya sincronizadas. De A vienen marcados todos los audios y subtítulos: desmarca los que no quieras. El video, los capítulos y los adjuntos de A se copian siempre. Si con lo elegido no queda ningún audio, lo avisa y pide confirmarlo. De B viene marcada la pista que estás midiendo. Para cada una de B puedes cambiar el idioma y el nombre, y dejarla como predeterminada. Si agregas un subtítulo ASS, se copian también las fuentes de B.

Al terminar, **Aceptar** vuelve a la ventana principal, y la barra de abajo muestra el nombre del archivo creado. **Nuevo**, abajo a la derecha, cierra A y B para empezar con otros archivos. Lo medido queda guardado y se recupera al volver a abrir el mismo par. Si un MKV aún se está creando, sigue su curso.

Necesita `mkvmerge`, que viene con [MKVToolNix](https://mkvtoolnix.download). Se busca junto a `mkv-offset.exe`, en el PATH y, en Windows, en `Archivos de programa\MKVToolNix`. En Linux instala el paquete `mkvtoolnix`. Si no está, el resto del programa funciona igual.

- **A y B no se tocan, y nunca se reemplaza un archivo.** Si el nombre ya existe, hay que elegir otro. Se escribe en un temporal `mkv-offset-….tmp` en la carpeta de destino, que recibe su nombre definitivo solo si todo salió bien. Al cancelar, fallar o cerrar la ventana se borra. Un corte de luz, apagar el equipo a mitad de la copia o terminar el programa a la fuerza puede dejarlo: bórralo a mano.
- **Si hay cortes no se puede crear**, porque un solo offset no sirve para toda la película.
- **Si B va a otra velocidad** solo se agregan subtítulos, con los tiempos corregidos. El audio hay que convertirlo antes con el comando de FFmpeg que muestra el panel.
- **Si la medición no es fiable** (sin medir, con poca confianza, ajustada a mano, distinta de los puntos fijados o con un resultado dudoso de **Medir toda la película**), lo avisa y pide confirmarlo.

```powershell
mkv-offset remux A.mkv B.mkv --offset 2500 --tracks a:0,s:1 -o salida.mkv
mkv-offset remux A.mkv B.srt --offset -7300 --ratio 25025/24000 --tracks s:0 -o salida.mkv
mkv-offset remux A.mkv B.mkv --offset 2500 --tracks a:0 --drop a:1,s:0 -o salida.mkv
```

`a:N` y `s:N` cuentan desde 0 los audios y los subtítulos: los de B en `--tracks` (se agregan) y los de A en `--drop` (se quitan). Sin `--drop` se copia todo lo de A. Las protecciones son las mismas. La CLI no revisa si hay cortes, cuánta confianza tiene la medición ni si queda algún audio.

En las pruebas, el audio agregado quedó a menos de 0,7 ms del offset pedido, y los subtítulos a menos de 0,1 ms. mkvmerge trabaja en milisegundos enteros, así que un offset con decimales se redondea y puede sumar hasta 0,5 ms.

### Mediciones recordadas

Al volver a abrir el mismo par de archivos se recuperan el offset, los puntos, las pistas elegidas y con qué se compara. Un aviso junto a **Analizar todo** lo indica: **Descartar** vuelve a 0 y borra lo guardado de ese par, y **Ocultar** solo quita el aviso. Lo recuperado cuenta como un paso del historial, así que Ctrl+Z vuelve a 0 (los puntos fijados se quedan). Si descartas por error, Ctrl+Z devuelve el offset y los puntos.

Los archivos se reconocen por ruta, tamaño y fecha de modificación. Se guardan los 200 pares más recientes en `%LOCALAPPDATA%\mkv-offset\mediciones.json`, nunca junto a las películas. Para olvidarlo todo, borra ese archivo. Si se daña, se aparta como `mediciones.dañado.json` y se empieza uno nuevo.

### Rendimiento del video

Para medir la fluidez con un archivo: `mkv-offset playbench <archivo> <t> <segundos> [--width 500]` imprime latencia del primer cuadro, cuadros mostrados y descartados, re-búsquedas y atraso medio y máximo.

### Subtítulos

B también puede ser un subtítulo: una pista de un MKV (elígela en el selector de B) o un archivo suelto `.srt`, `.ass`, `.ssa`, `.vtt`, `.sup` o `.idx`. Cada línea se ve como un bloque con su texto. Se arrastra, se deshace y se ajusta igual que un audio, y el texto aparece sobre el video de A. Mientras B sea subtítulo solo suena A. Los subtítulos de imagen (PGS, VobSub) muestran únicamente los tiempos.

Al pasar B de audio a subtítulos del mismo archivo se conservan el offset y los puntos: sirve para medir con el audio y comprobar los subtítulos.

El segundo selector de la fila de A («con …») elige la referencia de **Auto-alinear**:

- **Un subtítulo de A**, en cualquier idioma. Es lo más preciso y usa la pista completa. Detecta diferencias de velocidad (PAL y afines) y versiones con cortes distintos. Entre pistas de la misma edición el error típico es de 1 ms. Entre ediciones distintas, cada una coloca sus líneas a su manera: lo normal son 10–110 ms, y en un caso real fueron unos 680 ms.
- **Audio de A (voz)**, cuando A no tiene subtítulos. Busca la voz en una **Ventana** de 600 s alrededor del centro, dentro de un **Rango** de ±60 s. La precisión es de ~±150 ms: afina a oído. Activa **Superponer** para ver los bloques de B sobre el audio de A.

Si la confianza es menor que 20 % el offset no cambia. Las pistas forzadas tienen muy pocas líneas: mide con la completa del mismo archivo y usa el mismo offset.

Los tiempos salen del índice del MKV, sin leer la película entera. Si el archivo no trae ese índice, se extrae la pista con ffmpeg y tarda más.

```powershell
mkv-offset cues B.mkv s:0
mkv-offset measure-subs A.mkv s:0 B.srt
mkv-offset measure-subs A.mkv a:0 B.mkv s:2 --at 3000 --window 600 --range 60
```

`a:N` y `s:N` cuentan desde 0 los audios y los subtítulos. La salida es JSON.

### Vistas de audio

Elige **Vista** junto a **Ver todo** para cambiar ambos carriles. Pulsa **V** para recorrer las tres vistas cuando ningún control tenga el foco. Las franjas marcan audio pendiente de análisis en todas ellas.

- **Espectrograma** muestra la energía por frecuencia. En modo claro lo más fuerte es lo más oscuro; en modo oscuro, lo más claro. Úsalo para reconocer música o sonidos sostenidos. Al acercar a menos de 3 s aparece también la onda.
- **Onda** muestra los picos mínimos y máximos en tono tenue y el nivel eficaz (RMS) en tono intenso. La escala **dB** predeterminada deja ver diálogos bajos. **Lineal** conserva las proporciones de amplitud. Con mucho zoom se unen las muestras individuales.
- **Transitorios** destaca los inicios de sonido. Para cuadrar un doblaje, busca golpes de percusión, portazos u otros efectos compartidos y compara varios picos separados. Cada carril ajusta su escala al tramo visible, por lo que importa la posición de los picos más que su altura.

**dB** y **Lineal** solo se activan en Onda. En Onda y Transitorios, activa **Superponer** para ver el contorno de la otra pista con el offset aplicado. A aparece en turquesa y B en dorado, más oscuros en modo claro. Arrastra B para alinear los picos y A para recorrer la película.

### Análisis por tramos

Al abrir un MKV se muestran los primeros 45 s. Ajusta **Análisis inicial** antes de abrir para cambiarlo. El audio aparece en bloques de 10 s. Las franjas indican zonas pendientes. Puedes navegar por toda la duración desde que termina el sondeo.

Con hasta 180 s visibles se analiza automáticamente lo que falta en A y B, teniendo en cuenta el offset. En vistas más amplias, acerca el zoom o pulsa **Analizar vista**. **Analizar todo** recorre el resto en segundo plano. Cada pista indica los bloques completados y, al pasar el puntero, el intervalo activo. **Cancelar** detiene el análisis manual y conserva lo ya calculado. Los pedidos de la vista y del autoalineado tienen prioridad.

Del MKV se lee casi solo el audio y se salta el video, lo que se nota sobre todo con archivos grandes en red. Si un archivo no lo permite, el programa usa ffmpeg directamente sobre él, como antes.

**Si mediste con una pista TrueHD en una versión anterior al 23-12-2026, vuelve a medir.** Esas versiones colocaban el TrueHD de películas reales hasta 100 ms corrido, y distinto en cada punto. Las demás pistas no estaban afectadas.

### Pistas en idiomas distintos

**Auto-alinear** y `measure` también sirven entre doblajes: comparan la música y los efectos, que son comunes, y no las voces. No hay que activar nada. Si las dos pistas son del mismo idioma, todo sigue igual que antes.

- Lo normal es un offset exacto, con menos de 2 ms de error, y una confianza de 30 a 95 %.
- **Si la confianza es menor que 12 %, el offset no cambia** y un aviso lo dice. Un resultado así no se distingue del azar. Prueba en un momento con música o efectos, con una **Ventana** de 60 s o más, o con más **Rango** si el desfase puede ser mayor.
- Los tramos con puro diálogo o casi en silencio son los que más fallan.
- Algunos doblajes se mezclaron con la música corrida unos milisegundos, y no siempre los mismos. Ahí el offset puede variar de 2 a 20 ms entre un punto y otro: mide en varios y comprueba con el oído.
- Tarda más que con el mismo idioma: entre 0,5 y 1,5 s por punto, y unos 10 s con el Rango al máximo.

### Medir toda la película

**Medir toda la película** mide 10 puntos repartidos entre el 5 y el 88 % del tramo común y da un solo veredicto. No hace falta fijar puntos ni saber el offset aproximado: encuentra diferencias de hasta 5 minutos. Con las películas en un SSD tarda de 3 a 6 segundos; con TrueHD, de 20 a 30, y entre doblajes, de 4 a 25. Descartar películas distintas toma alrededor de medio minuto.

- **Offset fijo.** Se aplica solo. «10 de 10 puntos coinciden» indica cuántos lo confirman.
- **Velocidad distinta.** Un solo offset no sirve: usa el modelo y los comandos que aparecen debajo.
- **El offset cambia.** Son versiones con cortes distintos: indica el offset de cada parte y el minuto del cambio.
- **No se pudo medir.** Explica por qué y qué probar. Es lo normal entre películas distintas, aunque compartan el comienzo, y a veces entre doblajes.

Si coinciden menos de 5 puntos o la mitad o menos, o no coincide un extremo de la película, el resultado empieza con «Parece» o avisa «Solo 4 de 10 puntos coinciden»: compruébalo a oído. En un video de menos de dos minutos y medio siempre avisa. Un corte dentro del último 12 % puede pasar inadvertido.

Los puntos medidos reemplazan a los que hubiera. **Ctrl+Z** devuelve de una vez el offset y los puntos anteriores, también los que fijaste a mano. Si casi ningún punto es fiable, o si pulsas **Cancelar**, todo queda como estaba. Al reabrir el mismo par vuelve también el veredicto. Puedes seguir navegando y escuchando: lo que miras se lee primero. Cambiar de archivo o de pista detiene la medición.

El botón no aparece con un subtítulo en B: ahí **Auto-alinear** contra un subtítulo de A ya usa la pista completa. Contra la voz de A no se ofrece, porque su error (~±150 ms) no permite distinguir un corte pequeño.

```powershell
mkv-offset measure-all A.mkv 0 B.mkv 0
```

La salida es JSON: `verdict` (`fixed`, `speed`, `cuts` o `unclear`), `sure`, `text`, `offset_ms`, `speed`, `cuts`, `agree`, `planned` y `points`.

### Cortes en audio

Si dos puntos fijados tienen offsets distintos (40 ms o más) que ninguna velocidad conocida explica, el programa busca en qué minuto cambia. Mide ventanas de 30 s entre esos puntos, partiendo el tramo por la mitad cada vez, y al final compara segundo a segundo. Solo analiza lo necesario, muestra el avance y se puede **Cancelar**. El resultado se ve así:

> El offset cambia: +2000 ms hasta 00:02:30, +5000 ms después. Son versiones con cortes distintos: un solo offset no sirve

- Los puntos puestos a mano junto a un cambio se comprueban con el audio antes de usarlos.
- Los puntos con confianza menor que 12 % no se cuentan: vuelve a medirlos en un momento con música o efectos.
- También funciona entre doblajes, aunque el minuto suele quedar como aproximado, con unos 5 s de margen. Si puedes, usa pistas del mismo idioma.
- Si el offset cambia de a poco, es una diferencia de velocidad y se muestra como tal.
- Si A trae una escena que B no tiene, el minuto indicado es el comienzo de esa escena.
- Si no se puede ubicar con claridad, el aviso termina en "(minuto aproximado)".

**Ir a** recupera el punto y solicita el audio cercano. **Auto-alinear** espera a que haya datos en toda la ventana de búsqueda alrededor del offset actual. Cambiar de archivo o pista descarta el análisis anterior.

En la CLI, `measure` solo carga los bloques necesarios para los tiempos pedidos. Para comparar con la lectura continua añade `--full`. El campo JSON `decode_s` incluye ffprobe, decodificación y cálculo espectral, sin la correlación.

```powershell
mkv-offset measure A.mkv 0 B.mkv 0 --at 6600
mkv-offset measure A.mkv 0 B.mkv 0 --at 6600 --full
```

**A** es el video principal, el que se conserva. **B** es el archivo del que salen el audio o los subtítulos que se sincronizan. Arrastra A para moverte por la película y usa la rueda para acercar o alejar. Arrastra B para ajustar el offset. Con el botón derecho o central te mueves desde los dos carriles. Un aviso sobre cada carril lo recuerda hasta que lo arrastras por primera vez. Las flechas mueven 1 ms, Mayús mueve 10 ms y Ctrl un fotograma. Auto-alinear mide en el centro de la vista. Fija puntos separados para estimar la deriva. Si cambia la velocidad, el modelo es `t_A = r × t_B + d`.

Para subtítulos, usa `mkvmerge --sync TID:d,o/p` con el ID del subtítulo y `r = o/p`. En audio, estirar solo las marcas de tiempo puede producir cortes. Con deriva, el panel ofrece un ejemplo que recodifica el audio elegido de B en FLAC. `atempo=1/r` conserva el tono actual. Después se aplica el inicio de pista corregido (`r × inicio_B + d`, en las mismas unidades) añadiendo silencio si es positivo o recortando si es negativo. El archivo resultante ya incluye el desfase.

En `B4_pal_drift.mkv`, B va más rápido. Con `r = 25025/24000`, el tempo es `24000/25025 ≈ 0.959041`. Así, 100 s pasan a durar 104,271 s antes de adelantar el audio 312,81 ms. Con el inicio de −5 ms informado por ffprobe y el valor medido de d (−312,837 ms), el recorte total es de 318,051 ms.

```powershell
ffmpeg -i "B4_pal_drift.mkv" -map 0:a:0 -filter:a "atempo=0.9590409590,asetpts=PTS-STARTPTS,atrim=start=0.318051,asetpts=PTS-STARTPTS" -c:a flac "B-ajustado.mka"
```

Para probar la carga real y el arrastre con los archivos de ejemplo, ejecuta `cargo test --release gui_mkv -- --ignored`.

## Preview de video

Arrastra el borde izquierdo de **Video A** para ajustar el ancho. En pausa, sobre cualquiera de los dos carriles, el puntero elige el tiempo de A. Al salir, vuelve a **Centro A**. Los botones « 1 fot. y 1 fot. » desplazan el centro según la frecuencia de A, independientemente del ajuste manual de fps del audio.

En pausa, debajo de cada imagen se indica el tiempo real del primer fotograma que alcanza el instante pedido y su número aproximado desde cero. **Mostrar también B** usa el offset actual. Con +2500 ms y A en 10 s, B se busca en 7,5 s. Mientras se carga la nueva imagen se conserva la anterior.

Para HDR10 o HLG se recomienda FFmpeg con `zscale` y `tonemap`. Si la conversión a SDR falla, el panel lo indica y muestra la imagen sin convertir.

```powershell
mkv-offset frame testdata/V_timecode.mkv 61.5 captura.ppm --width 640
```

Escribe un PPM P6 y devuelve JSON con el tiempo solicitado, el PTS en segundos, el tamaño y los indicadores HDR. El ancho predeterminado es 640 px.

## Versión portable

Un solo `mkv-offset.exe`, con ffmpeg y ffprobe adentro, que funciona en cualquier Windows de 64 bits sin instalar nada.
El de Linux, `mkv-offset-linux-x86_64`, funciona en distribuciones x86 de 64 bits con glibc 2.35 o posterior (Ubuntu 22.04, Debian 12, Fedora 36)
y usa `libasound2`, que casi todos los escritorios ya traen; antes de abrirlo hay que darle permiso con `chmod +x`.
Solo requiere un driver de video con OpenGL. Para compilarla, deja `ffmpeg.exe`, `ffprobe.exe` y `FFMPEG-LICENSE.txt`
en `dist/ffmpeg/` o, en Linux, `ffmpeg`, `ffprobe` y `FFMPEG-LICENSE.txt` en `dist/ffmpeg-linux/`:

```powershell
cargo build --release --features portable
```

La primera vez comprime los tres archivos, lo que tarda unos minutos. Sin la feature no hacen falta.

`ffmpeg.exe` y `ffprobe.exe` se buscan en este orden:

1. Junto a `mkv-offset.exe`, para poder usar otra versión.
2. Los incluidos, si los hay. La primera vez se sacan a `%LOCALAPPDATA%\mkv-offset\ffmpeg-<id>\` (unos 460 MB; 360 MB en Linux) y después
   se reutilizan. En Windows, si ahí no se puede escribir, van a la carpeta temporal. Esa carpeta se puede borrar: se vuelve a crear.
   Una versión con otro ffmpeg borra la anterior.
3. En el PATH.

El runtime de C también va incluido (`.cargo/config.toml`, `+crt-static`): no depende de `VCRUNTIME140.dll`.

## Licencia

[MIT](../LICENSE). ffmpeg y ffprobe son programas aparte, con su propia licencia.
