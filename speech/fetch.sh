#!/usr/bin/env bash
# Downloads the speech recogniser (sherpa-onnx), its English model (NVIDIA Parakeet Unified 0.6B),
# the voice detector (Silero) and scrcpy's phone-side server, and checks each file.
set -euo pipefail
DIR="$1"
SHERPA=1.13.8
SCRCPY=5.0.1
MODEL=sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-non-streaming
RELEASES=https://github.com/k2-fsa/sherpa-onnx/releases/download

mkdir -p "$DIR"
cat > "$DIR/SHA256SUMS" <<'SUMS'
a5e223392c90e75f8144cdb5eb95af7625db389e39edef2bd1a9c872b3298fe6  decoder.int8.onnx
6716910b7a0833997fec7a410494c995d70124001a0e9b66d6370d6aced577e0  encoder.int8.onnx
869f43f7d24595c55581ad3bf249a935fb8a71389fbdaa7504b9f46f93140f8a  joiner.int8.onnx
4b3607aebd1784b26b6f9b20e4bd974c7ab8287043e4d095cb7d2cb40b5e566e  libonnxruntime.so
b8351ca1632571ac108adbb317bcc4bf7cfe84b72690e3017316b0da3e1e344f  libsherpa-onnx-c-api.so
764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536  scrcpy-server-5.0.1
dc0b4584ab2e4ddbf888425c076c61b736e7356a015250db7d307e6f1a8188ff  tokens.txt
c36d490aff5ab924ca6c7aeec4d8f6bd3d22db6fa17611b9c5b17eae58ac3a20  vad.onnx
SUMS
good() { (cd "$DIR" && sha256sum --quiet --check SHA256SUMS) >/dev/null 2>&1; }
good && exit 0

free="$(df --output=avail -BM "$DIR" | tail -1 | tr -dc 0-9)"
[ "$free" -gt 900 ] || { echo "Voice input needs 900 MB of free disk space." >&2; exit 1; }
echo "Downloading the speech model (about 520 MB, once)."
fetch() { curl -fL --retry 3 --no-progress-meter "$1"; }
fetch "$RELEASES/asr-models/$MODEL.tar.bz2" \
  | tar xj -C "$DIR" --strip-components=1 --wildcards '*/encoder.int8.onnx' '*/decoder.int8.onnx' '*/joiner.int8.onnx' '*/tokens.txt'
fetch "$RELEASES/v$SHERPA/sherpa-onnx-v$SHERPA-linux-x64-shared.tar.bz2" \
  | tar xj -C "$DIR" --strip-components=2 --wildcards '*/lib/libonnxruntime.so' '*/lib/libsherpa-onnx-c-api.so'
fetch "$RELEASES/asr-models/silero_vad.int8.onnx" > "$DIR/vad.onnx"
fetch "https://github.com/Genymobile/scrcpy/releases/download/v$SCRCPY/scrcpy-server-v$SCRCPY" > "$DIR/scrcpy-server-$SCRCPY"
good || { echo "A download does not match its checksum." >&2; exit 1; }
