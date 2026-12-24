#!/bin/sh
# Doblajes sintéticos: la misma música y efectos, voces distintas. Uso: sh generate_dubs.sh (desde testdata/)
set -e
F="ffmpeg -hide_banner -v error -y"
D=120
noise() { echo "anoisesrc=d=$D:c=$1:r=48000:a=$2:seed=$3"; }
# Música y efectos en estéreo: ráfagas aperiódicas, con parte común y parte propia de cada lado.
$F -f lavfi -i "$(noise pink 0.5 11)" -f lavfi -i "$(noise pink 0.5 12)" -f lavfi -i "$(noise white 0.3 13)" -filter_complex \
"[0]volume='0.05+gt(sin(1.3*t)+sin(2.9*t+1)+sin(0.71*t+2),0.9)':eval=frame[l];
[1]volume='0.05+gt(sin(1.7*t+1)+sin(2.3*t)+sin(0.57*t+1),0.9)':eval=frame[r];
[2]highpass=f=900,volume='exp(-9*mod(t+0.4*sin(0.9*t),1.37))':eval=frame[m];
[l][r][m]amerge=inputs=3,pan=stereo|c0=0.06*c0+0.04*c2|c1=0.06*c1+0.04*c2" -c:a pcm_s16le fx.wav
# Voces: ruido grave en sílabas, otra semilla y otro ritmo en cada idioma. Mandan sobre lo demás.
$F -f lavfi -i "$(noise brown 0.9 21)" -af "bandpass=f=350:w=500,volume='5*max(0,sin(23*t+3*sin(1.1*t)))*gt(sin(0.8*t)+sin(1.9*t),-0.6)':eval=frame" -c:a pcm_s16le v1.wav
$F -f lavfi -i "$(noise brown 0.9 22)" -af "bandpass=f=420:w=500,volume='5*max(0,sin(27*t+3*sin(1.4*t+1)))*gt(sin(0.9*t+1)+sin(1.7*t),-0.6)':eval=frame" -c:a pcm_s16le v2.wav
# $1 voz, $2 filtro de tiempo de la mezcla, $3 archivo, $4 idioma. Pista 0: 5.1. Pista 1: estéreo.
mix() {
  $F -f lavfi -i "color=c=gray:s=160x90:r=24:d=$D" -i fx.wav -i "$1" -filter_complex \
"[1]asplit=2[f][g];[2]aformat=channel_layouts=mono,asplit=2[c][d];[f]pan=5.1(side)|FL=c0|FR=c1|SL=0.4*c0|SR=0.4*c1[s];
[s][c]amerge=inputs=2,pan=5.1(side)|FL=c0|FR=c1|FC=c6|SL=c4|SR=c5,$2[six];
[g][d]amerge=inputs=2,pan=stereo|c0=0.8*c0+0.5*c2|c1=0.8*c1+0.5*c2,$2[two]" \
    -map 0:v -map "[six]" -map "[two]" -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a ac3 -b:a:0 384k -b:a:1 192k \
    -metadata:s:a:0 language="$4" -metadata:s:a:1 language="$4" -shortest "$3"
}
mix v1.wav anull E_original.mkv eng
mix v2.wav "volume=0.7,adelay=1350:all=1" E_doblaje_minus1350.mkv spa
rm -f fx.wav v1.wav v2.wav
