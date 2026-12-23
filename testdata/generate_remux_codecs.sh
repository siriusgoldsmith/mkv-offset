#!/bin/sh
# Pistas DTS y TrueHD (códecs típicos de remux) con offsets conocidos. Uso: sh generate_remux_codecs.sh (desde testdata/)
set -e
F="ffmpeg -hide_banner -v error -y"
D=300
$F -f lavfi -i "anoisesrc=d=$D:c=pink:r=48000:a=0.5:seed=42" \
   -f lavfi -i "aevalsrc='0.25*sin(2*PI*(400+250*sin(0.37*t))*t)':d=$D:s=48000" \
   -filter_complex "[0]volume='0.05+0.95*gt(sin(1.3*t)+sin(2.9*t+1)+sin(0.71*t+2),1.2)':eval=frame[n];[1]volume='gt(sin(0.53*t+0.4)+sin(2.1*t),0.8)':eval=frame[s];[n][s]amix=inputs=2:normalize=0,pan=5.1|c0=c0|c1=c0|c2=c0|c3=0.5*c0|c4=c0|c5=c0" \
   -c:a pcm_s24le src51.wav
VID="-f lavfi -i color=c=gray:s=160x90:r=24:d=$D"
VENC="-c:v libx264 -preset ultrafast -pix_fmt yuv420p"
# DTS 5.1, contenido empieza 1.0 s después -> offset +1000 ms vs A.mkv pista 0
$F $VID -i src51.wav -filter_complex "[1]atrim=start=1,asetpts=PTS-STARTPTS[o]" -map 0:v -map "[o]" $VENC -c:a dca -strict -2 -b:a 1509k C_dts_plus1000.mkv
# TrueHD 5.1, 0.25 s de silencio al inicio -> offset -250 ms vs A.mkv pista 0
$F $VID -i src51.wav -filter_complex "[1]adelay=250:all=1[o]" -map 0:v -map "[o]" $VENC -c:a truehd -strict -2 C_truehd_minus250.mkv
rm -f src51.wav
