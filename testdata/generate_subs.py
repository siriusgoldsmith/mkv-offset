"""Archivos de prueba de subtítulos. Uso: python testdata/generate_subs.py (ffmpeg en el PATH).

S_A.mkv      5.1: voz sintética solo en el canal central, música fuerte en L/R.
             Subtítulos s:0 (eng, SRT) y s:1 (rus, ASS), sincronizados con la voz.
S_B.mkv      Audio de silencio, s:0 (spa) con otra segmentación y 3,7 s antes: offset +3700 ms.
S_pal.srt    El mismo spa a velocidad 25/23.976: t_A = 25025/24000 * t_B - 7.3 s.
S_cp1252.srt Como S_B pero externo, en Windows-1252 y con CRLF: offset +3700 ms.
S_B.sup y S_pgs.mkv (si hay mkvmerge) son PGS a +3700 ms, el MKV usa zlib.
S_B.ass, S_B.vtt  Como S_B, externos.
S_corte.srt  Offset +2000 ms hasta 450 s y +5000 ms después (otra versión de la película).
"""
import random, subprocess, wave, pathlib, numpy as np
D = pathlib.Path(__file__).parent
R = random.Random(7); N = np.random.default_rng(7)
LEN = 900; HZ = 16000
cues = []; t = 12.0
while t < LEN - 15:
    d = R.uniform(0.9, 4.5); cues.append((round(t, 3), round(t + d, 3))); t += d + R.choice([0.084, 0.084, R.uniform(.3, 3), R.uniform(3, 14)])
n = LEN * HZ; tt = np.arange(n) / HZ
def band(x, lo, hi):
    f = np.fft.rfft(x); q = np.fft.rfftfreq(n, 1 / HZ); f[(q < lo) | (q > hi)] = 0; y = np.fft.irfft(f, n); return y / y.std()
gate = np.zeros(n)
for a, b in cues:
    gate[int((a + R.uniform(-.03, .12)) * HZ):int((b - R.uniform(.05, .6)) * HZ)] = 1
voice = band(N.normal(size=n), 250, 3000) * gate * (.55 + .45 * np.sin(2 * np.pi * 4.3 * tt)) * 3000
music = band(N.normal(size=n), 60, 5000) * np.interp(tt, np.arange(0, LEN + 9, 9), N.uniform(300, 5000, LEN // 9 + 1))
amb = N.normal(size=n) * 60
ch = np.stack([music, music * .9, voice + amb, amb, amb, amb], 1).clip(-32000, 32000).astype('<i2')
with wave.open(str(D / 'tmp.wav'), 'wb') as w:
    w.setnchannels(6); w.setsampwidth(2); w.setframerate(HZ); w.writeframes(ch.tobytes())
def ts(t, sep=','):
    m = round(t * 1000); return f'{m//3600000:02}:{m//60000%60:02}:{m//1000%60:02}{sep}{m%1000:03}'
def srt(c, txt): return '\n'.join(f'{i+1}\n{ts(a)} --> {ts(b)}\n{txt} {i+1}\n' for i, (a, b) in enumerate(c))
def ass(c, txt):
    h = lambda t: f'{int(t//3600)}:{int(t//60%60):02}:{t%60:05.2f}'
    return '[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,20\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n' + ''.join(f'Dialogue: 0,{h(a)},{h(b)},Default,,0,0,0,,{{\\i1}}{txt}, con coma\\Nsegunda {i+1}\n' for i, (a, b) in enumerate(c))
# spa: une algunas líneas y omite otras, como una traducción real.
spa = []; i = 0
while i < len(cues):
    a, b = cues[i]; p = R.random()
    if p < .12 and i + 1 < len(cues) and cues[i + 1][0] - b < .1: b = cues[i + 1][1]; i += 1
    elif p < .18: i += 1; continue
    spa.append((a, b)); i += 1
sh = [(a - 3.7, b - 3.7) for a, b in spa]
put = lambda f, s, enc='utf-8': (D / f).write_bytes(s.encode(enc))
put('tmp_eng.srt', srt(cues, 'Line')); put('tmp_rus.ass', ass(cues, 'Строка')); put('tmp_spa.srt', srt(sh, '¿Línea ñandú?'))
put('S_pal.srt', srt([((a + 7.3) * 24000 / 25025, (b + 7.3) * 24000 / 25025) for a, b in spa], 'PAL'))
put('S_cp1252.srt', srt(sh, '¿Línea ñandú?').replace('\n', '\r\n'), 'cp1252')
put('S_B.ass', ass(sh, 'Línea')); put('S_B.vtt', 'WEBVTT\n\n' + ''.join(f'{ts(a,".")} --> {ts(b,".")} align:start\nLínea\n\n' for a, b in sh))
put('S_corte.srt', srt([(a - (2 if a < 450 else 5), b - (2 if a < 450 else 5)) for a, b in spa], 'Corte'))
ff = ['ffmpeg', '-y', '-v', 'error']
subprocess.run(ff + ['-channel_layout', '5.1', '-i', D / 'tmp.wav', '-i', D / 'tmp_eng.srt', '-i', D / 'tmp_rus.ass', '-map', '0:a', '-map', '1', '-map', '2', '-ar', '48000', '-c:a', 'ac3', '-b:a', '224k', '-c:s:0', 'srt', '-c:s:1', 'ass', '-metadata:s:s:0', 'language=eng', '-metadata:s:s:1', 'language=rus', D / 'S_A.mkv'], check=True)
subprocess.run(ff + ['-f', 'lavfi', '-i', f'anullsrc=r=48000:cl=mono:d={LEN}', '-i', D / 'tmp_spa.srt', '-map', '0', '-map', '1', '-c:a', 'ac3', '-b:a', '64k', '-c:s', 'srt', '-metadata:s:s:0', 'language=spa', '-metadata:s:s:0', 'title=Latino', D / 'S_B.mkv'], check=True)
for f in D.glob('tmp*'): f.unlink()
print(len(cues), len(spa))

def pgs(cues):
    from struct import pack
    out = bytearray()
    def segment(kind, data):
        out.extend(pack('>2sIIBH', b'PG', round(t * 90000), 0, kind, len(data)) + data)
    for i, (start, end) in enumerate(cues):
        for clear, t in enumerate((start, end)):
            pcs = pack('>HHBHBBBB', 1920, 1080, 0x10, 2*i+clear, 0 if clear else 128, 0, 0, 1-clear)
            segment(0x16, pcs if clear else pcs + pack('>HBBHH', 0, 0, 0, 960, 960))
            segment(0x17, pack('>BBHHHH', 1, 0, 960, 960, 2, 2))
            if not clear:
                segment(0x14, bytes([0, 0, 1, 235, 128, 128, 255]))
                segment(0x15, bytes.fromhex('0000 00 c0 00000c 0002 0002 01010000 01010000'))
            segment(0x80, b'')
    return out

import shutil
sup = D / 'S_B.sup'
sup.write_bytes(pgs(sh))
merge = shutil.which('mkvmerge') or pathlib.Path(r'C:\Program Files\MKVToolNix\mkvmerge.exe')
if pathlib.Path(merge).is_file():
    subprocess.run([merge, '-o', D / 'S_pgs.mkv', '--compression', '0:zlib', sup], check=True)
