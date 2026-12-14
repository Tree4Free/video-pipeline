#!/bin/sh
# Temporary diagnosis: AV1 round trip with the ffmpeg of the encoder image.
set -u
cd /tmp
ffmpeg -hide_banner -version | head -3
ffmpeg -hide_banner -h encoder=libsvtav1 2>&1 | head -3
ffmpeg -hide_banner -loglevel error -f lavfi -i "testsrc2=size=320x240:rate=15:duration=8" -f lavfi -i "sine=frequency=440:duration=8" -c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac -shortest -movflags +faststart h264.mp4
ffmpeg -hide_banner -loglevel error -f lavfi -i "testsrc2=size=320x240:rate=15:duration=8" -f lavfi -i "sine=frequency=440:duration=8" -c:v mpeg4 -q:v 5 -pix_fmt yuv420p -c:a aac -shortest -movflags +faststart m4.mp4
run() { # name input crf extra...
  name=$1; in=$2; crf=$3; shift 3
  ffmpeg -hide_banner -nostdin -y -loglevel error -nostats -i "$in" -map 0:V:0 -map 0:a:0 -map_metadata 0 -map_chapters 0 \
    -c:v libsvtav1 -preset 12 -crf "$crf" "$@" -c:a:0 copy -movflags +faststart "$name.mp4"
  echo "== $name: encode exit $? size $(stat -c %s "$name.mp4" 2>/dev/null)"
  ffmpeg -hide_banner -nostdin -v error -xerror -i "$name.mp4" -map 0 -f null - > "$name.log" 2>&1
  echo "== $name: decode exit $?"; head -3 "$name.log"
}
run m4_crf45 m4.mp4 45
run h264_crf45 h264.mp4 45
run h264_crf1 h264.mp4 1
run av1_crf45 m4_crf45.mp4 45
run av1_crf45_from_h264 h264_crf45.mp4 45
ffprobe -hide_banner -v error -show_streams -select_streams v h264_crf45.mp4 | grep -E 'codec_name|profile|pix_fmt|color|level'
ffprobe -hide_banner -v error -show_streams -select_streams v m4_crf45.mp4 | grep -E 'codec_name|profile|pix_fmt|color|level'
echo "== decode with native av1 decoder"
ffmpeg -hide_banner -nostdin -v error -xerror -c:v av1 -i h264_crf45.mp4 -map 0 -f null - > native.log 2>&1; echo "exit $?"; head -3 native.log
