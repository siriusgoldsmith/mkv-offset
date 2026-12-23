#!/bin/sh
# Genera MKV sintéticos con offsets conocidos. Uso: sh generate.sh (desde testdata/)
set -e
F="ffmpeg -hide_banner -v error -y"
D=300
# Fuente: ruido rosa con envolvente aperiódica + tono que varía, 48 kHz estéreo
$F -f lavfi -i "anoisesrc=d=$D:c=pink:r=48000:a=0.5:seed=42" \
   -f lavfi -i "aevalsrc='0.25*sin(2*PI*(400+250*sin(0.37*t))*t)':d=$D:s=48000" \
   -filter_complex "[0]volume='0.05+0.95*gt(sin(1.3*t)+sin(2.9*t+1)+sin(0.71*t+2),1.2)':eval=frame[n];[1]volume='gt(sin(0.53*t+0.4)+sin(2.1*t),0.8)':eval=frame[s];[n][s]amix=inputs=2:normalize=0,pan=stereo|c0=c0|c1=c0" \
   -c:a pcm_s16le src.wav
VID="-f lavfi -i color=c=gray:s=160x90:r=24:d=$D"
VENC="-c:v libx264 -preset ultrafast -pix_fmt yuv420p"
# A: referencia. Audio 0 = AC3 eng; audio 1 = E-AC3 spa (pasabajos)
$F $VID -i src.wav -filter_complex "[1]lowpass=f=2500[l]" -map 0:v -map 1:a -map "[l]" $VENC \
   -c:a:0 ac3 -b:a:0 384k -c:a:1 eac3 -b:a:1 256k \
   -metadata:s:a:0 language=eng -metadata:s:a:0 title="Original" -metadata:s:a:1 language=spa -metadata:s:a:1 title="Latino" A.mkv
# B1: contenido empieza 2.5 s más tarde + mezcla distinta + ruido, FLAC 44.1 kHz -> offset +2500 ms
$F $VID -i src.wav -f lavfi -i "anoisesrc=d=$D:c=white:r=48000:a=0.03:seed=7" \
   -filter_complex "[1]atrim=start=2.5,asetpts=PTS-STARTPTS,lowpass=f=3000,highpass=f=120[a];[a][2]amix=inputs=2:normalize=0:duration=first,aresample=44100[o]" \
   -map 0:v -map "[o]" $VENC -c:a flac -metadata:s:a:0 language=spa B1_plus2500.mkv
# B2: 0.8 s de silencio al inicio, AAC -> offset -800 ms
$F $VID -i src.wav -filter_complex "[1]adelay=800:all=1[o]" -map 0:v -map "[o]" $VENC -c:a aac -b:a 192k B2_minus800.mkv
# B3: mismo audio, pero el stream de audio arranca en t=0.5 s del contenedor -> offset -500 ms
$F $VID -itsoffset 0.5 -i src.wav -map 0:v -map 1:a $VENC -c:a ac3 -b:a 384k B3_start500.mkv
# B4: aceleración PAL (24000/1001 -> 25, sin corrección de tono) + 0.3 s de retraso, DTS-like via ac3
$F -f lavfi -i "color=c=gray:s=160x90:r=25:d=290" -i src.wav \
   -filter_complex "[1]asetrate=50050,aresample=48000,adelay=300:all=1[o]" -map 0:v -map "[o]" $VENC -c:a ac3 -b:a 384k -shortest B4_pal_drift.mkv
rm -f src.wav
# Videos para el preview (ver README.md)
FONT="fontfile='C\:/Windows/Fonts/arial.ttf'"
$F -f lavfi -i "color=c=0x203040:s=640x360:r=24000/1001:d=120,drawtext=$FONT:text='%{pts\:hms}':fontsize=56:fontcolor=white:x=20:y=20,drawtext=$FONT:text='frame %{n}':fontsize=40:fontcolor=yellow:x=20:y=100" \
   -f lavfi -i "anoisesrc=d=120:c=pink:r=48000:a=0.3:seed=9" -c:v libx264 -preset veryfast -crf 23 -g 240 -c:a ac3 -shortest V_timecode.mkv
$F -f lavfi -i "testsrc2=s=1280x720:r=24000/1001:d=30,drawtext=$FONT:text='%{pts\:hms}':fontsize=56:fontcolor=white:x=20:y=20" \
   -f lavfi -i "anoisesrc=d=30:c=pink:r=48000:a=0.3:seed=5" \
   -c:v libx265 -preset ultrafast -pix_fmt yuv420p10le -x265-params "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc" \
   -color_primaries bt2020 -color_trc smpte2084 -colorspace bt2020nc -c:a ac3 -shortest V_hdr10.mkv
