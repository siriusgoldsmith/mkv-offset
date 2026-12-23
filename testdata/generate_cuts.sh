#!/bin/sh
# Versión de A.mkv con un corte conocido. Uso: sh generate_cuts.sh (desde testdata/, tras generate.sh)
# Le faltan los 2 primeros segundos y 3 s más desde 150 s:
# +2000 ms hasta 00:02:30 de A y +5000 ms después de 00:02:33.
set -e
ffmpeg -hide_banner -v error -y -i A.mkv -filter_complex \
   "[0:a:0]asplit[x][y];[x]atrim=2:150,asetpts=PTS-STARTPTS[p];[y]atrim=153:300,asetpts=PTS-STARTPTS[q];[p][q]concat=n=2:v=0:a=1[o]" \
   -map "[o]" -c:a ac3 -b:a 256k -metadata:s:a:0 language=spa D_corte.mkv
