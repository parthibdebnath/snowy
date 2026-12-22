// A narrow door to sherpa-onnx, which is loaded only by the process that listens.
// The panel itself never pays for it.

#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "sherpa-onnx-c-api.h"

#define FN(name) static __typeof__(name) *p_##name;
#define ALL(X)                                  \
    X(SherpaOnnxCreateOfflineRecognizer)        \
    X(SherpaOnnxDestroyOfflineRecognizer)       \
    X(SherpaOnnxCreateOfflineStream)            \
    X(SherpaOnnxDestroyOfflineStream)           \
    X(SherpaOnnxAcceptWaveformOffline)          \
    X(SherpaOnnxDecodeOfflineStream)            \
    X(SherpaOnnxGetOfflineStreamResult)         \
    X(SherpaOnnxDestroyOfflineRecognizerResult) \
    X(SherpaOnnxCreateVoiceActivityDetector)    \
    X(SherpaOnnxVoiceActivityDetectorAcceptWaveform) \
    X(SherpaOnnxVoiceActivityDetectorDetected)  \
    X(SherpaOnnxVoiceActivityDetectorClear)
ALL(FN)

static const SherpaOnnxOfflineRecognizer *recognizer;
static const SherpaOnnxVoiceActivityDetector *detector;

// Loads the library and the small voice detector. Returns 0 on success.
int snowy_speech_open(const char *dir) {
    char path[4096];
    snprintf(path, sizeof path, "%s/libonnxruntime.so", dir);
    if (!dlopen(path, RTLD_NOW | RTLD_GLOBAL)) return -1;
    snprintf(path, sizeof path, "%s/libsherpa-onnx-c-api.so", dir);
    void *lib = dlopen(path, RTLD_NOW);
    if (!lib) return -1;
#define GET(name) if (!(p_##name = (__typeof__(name) *)dlsym(lib, #name))) return -1;
    ALL(GET)
    snprintf(path, sizeof path, "%s/vad.onnx", dir);
    SherpaOnnxVadModelConfig v;
    memset(&v, 0, sizeof v);
    v.silero_vad.model = path;
    v.silero_vad.threshold = 0.5f;
    v.silero_vad.min_silence_duration = 0.25f;
    v.silero_vad.min_speech_duration = 0.1f;
    v.silero_vad.max_speech_duration = 3600.0f;
    v.silero_vad.window_size = 512;
    v.sample_rate = 16000;
    v.num_threads = 1;
    v.provider = "cpu";
    detector = p_SherpaOnnxCreateVoiceActivityDetector(&v, 60.0f);
    return detector ? 0 : -2;
}

// Loads the recogniser, which takes a second or two. Returns 0 on success.
int snowy_speech_load(const char *dir, int threads) {
    char enc[4096], dec[4096], join[4096], tok[4096];
    snprintf(enc, sizeof enc, "%s/encoder.int8.onnx", dir);
    snprintf(dec, sizeof dec, "%s/decoder.int8.onnx", dir);
    snprintf(join, sizeof join, "%s/joiner.int8.onnx", dir);
    snprintf(tok, sizeof tok, "%s/tokens.txt", dir);
    SherpaOnnxOfflineRecognizerConfig c;
    memset(&c, 0, sizeof c);
    c.feat_config.sample_rate = 16000;
    c.feat_config.feature_dim = 80;
    c.model_config.transducer.encoder = enc;
    c.model_config.transducer.decoder = dec;
    c.model_config.transducer.joiner = join;
    c.model_config.tokens = tok;
    c.model_config.num_threads = threads;
    c.model_config.provider = "cpu";
    c.model_config.model_type = "nemo_transducer";
    c.decoding_method = "greedy_search";
    recognizer = p_SherpaOnnxCreateOfflineRecognizer(&c);
    return recognizer ? 0 : -1;
}

// Gives back the memory of the recogniser, by far the largest part.
void snowy_speech_unload(void) {
    if (recognizer) p_SherpaOnnxDestroyOfflineRecognizer(recognizer);
    recognizer = NULL;
}

// Feeds 512 samples and returns whether someone is speaking.
int snowy_speech_voice(const float *samples) {
    p_SherpaOnnxVoiceActivityDetectorAcceptWaveform(detector, samples, 512);
    int speaking = p_SherpaOnnxVoiceActivityDetectorDetected(detector);
    p_SherpaOnnxVoiceActivityDetectorClear(detector);
    return speaking;
}

// Writes what was said, as UTF-8, and returns its length.
int snowy_speech_text(const float *samples, int n, char *out, int room) {
    const SherpaOnnxOfflineStream *s = p_SherpaOnnxCreateOfflineStream(recognizer);
    if (!s) return 0;
    p_SherpaOnnxAcceptWaveformOffline(s, 16000, samples, n);
    p_SherpaOnnxDecodeOfflineStream(recognizer, s);
    const SherpaOnnxOfflineRecognizerResult *r = p_SherpaOnnxGetOfflineStreamResult(s);
    int len = 0;
    if (r) {
        if (r->text) {
            len = (int)strnlen(r->text, room);
            memcpy(out, r->text, len);
        }
        p_SherpaOnnxDestroyOfflineRecognizerResult(r);
    }
    p_SherpaOnnxDestroyOfflineStream(s);
    return len;
}
