# Third-party software

Included in this repository:

- `speech/sherpa-onnx-c-api.h` from [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), Apache License 2.0

Downloaded by `snowy setup`, from their own release pages, and checked against known checksums:

- [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), Apache License 2.0, with [ONNX Runtime](https://github.com/microsoft/onnxruntime), MIT
- NVIDIA Parakeet Unified 0.6B speech model, as converted by sherpa-onnx, under NVIDIA's own terms for the model
- [Silero VAD](https://github.com/snakers4/silero-vad), MIT
- The server from [scrcpy](https://github.com/Genymobile/scrcpy), Apache License 2.0, for the microphone of an Android phone

The Rust libraries built into the program are listed in `Cargo.lock`. `cargo tree --format "{p} {l}"` shows their licenses.
