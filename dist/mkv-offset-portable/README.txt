mkv-offset (portable)

Copy this whole folder to any 64-bit Windows 10/11 PC and open mkv-offset.exe.
There is nothing to install: it uses the ffmpeg.exe and ffprobe.exe in this same folder
(if you remove them, it looks for them in the PATH). Only "Create MKV..." also needs mkvmerge:
install MKVToolNix or put mkvmerge.exe in this folder.

Usage:  mkv-offset.exe "remux.mkv" "other.mkv"   (or drag the files onto the window)

Measure whole movie: one button that measures 10 points and tells you whether the offset is
fixed, B runs at a different speed or there are cuts, with the offset of each part. Ctrl+Z undoes it.
      mkv-offset.exe measure-all A.mkv 0 B.mkv 0

Dubs: Auto-align also works between different languages, because it compares the music and
the effects. If there is no clear match, it tells you and does not move B.

Create MKV...: saves a new file with the tracks you choose from A and B, with those from B
already in sync. The video, chapters and attachments of A are always copied. A and B are not
touched, and an existing file is never replaced. It cannot create a file when there are cuts;
if B runs at a different speed, it only adds subtitles.
      mkv-offset.exe remux A.mkv B.mkv --offset 2500 --tracks a:0,s:1 -o output.mkv
Use --drop a:1,s:0 to remove tracks from A.

Measuring one point without the window:
      mkv-offset.exe measure A.mkv 0 B.mkv 0 --at 600 --at 3600 [--window 60] [--range 10]

Subtitles: B can be a subtitle track in the MKV (choose it in the B selector) or a separate
.srt .ass .vtt .sup file. Auto-align compares it with a subtitle track of A in any language
or, if A has none, with the voices in its audio (accurate to about 150 ms).
      mkv-offset.exe measure-subs A.mkv s:0 B.srt

It opens in light mode. The "Dark mode" button, at the top right, changes it and is remembered.
At the very bottom right, next to the GitHub link, you choose the language (Español / English).
The first time, it uses the Windows language.

Loop section (R key): repeats a few seconds around the center while you adjust B.
Cuts: if you add points with different offsets, the program finds the minute where they change.
When you open the same pair of files again, the measurement is restored. It is saved in
%LOCALAPPDATA%\mkv-offset\mediciones.json (delete it to forget everything).
If you measured with a TrueHD track before 23 December 2026, measure again: it could be
off by up to 100 ms.

Offset = t_A - t_B in ms. Positive = delay the tracks of B (mkvmerge --sync TID:offset).

ffmpeg/ffprobe: gyan.dev "full" build 9.1, GPLv3 license (see FFMPEG-LICENSE.txt).
Requires a graphics card with OpenGL (any normal driver; it may fail in VMs without acceleration).
