#include <jni.h>
#include <opus.h>
#include <cstdint>
#include <new>

namespace {
struct DecoderState {
    OpusDecoder* decoder;
    int frame_samples;
    int channels;
};
}  // namespace

extern "C" {

JNIEXPORT jlong JNICALL
Java_in_dev_duosound_audio_OpusDecoder_nativeCreate(
    JNIEnv* /*env*/, jobject /*thiz*/, jint sampleRate, jint channels, jint frameMs) {
    if ((frameMs != 10 && frameMs != 20) || (channels != 1 && channels != 2) || sampleRate != 48000) {
        return 0;
    }
    int err = OPUS_OK;
    OpusDecoder* dec = opus_decoder_create(sampleRate, channels, &err);
    if (!dec || err != OPUS_OK) {
        return 0;
    }
    auto* state = new (std::nothrow) DecoderState{
        dec,
        (sampleRate * frameMs) / 1000,
        channels,
    };
    if (!state) {
        opus_decoder_destroy(dec);
        return 0;
    }
    return reinterpret_cast<jlong>(state);
}

JNIEXPORT jint JNICALL
Java_in_dev_duosound_audio_OpusDecoder_nativeDecode(
    JNIEnv* env,
    jobject /*thiz*/,
    jlong handle,
    jbyteArray packet,
    jint offset,
    jint length,
    jshortArray pcmOut,
    jboolean decodeFec) {
    auto* state = reinterpret_cast<DecoderState*>(handle);
    if (!state || !state->decoder || !pcmOut) {
        return -1;
    }
    jsize outLen = env->GetArrayLength(pcmOut);
    if (outLen < state->frame_samples * state->channels) {
        return -2;
    }

    jshort* outPtr = env->GetShortArrayElements(pcmOut, nullptr);
    if (!outPtr) {
        return -3;
    }

    int decoded = 0;
    if (packet == nullptr || length <= 0) {
        // Packet Loss Concealment (PLC)
        decoded = opus_decode(
            state->decoder,
            nullptr,
            0,
            reinterpret_cast<opus_int16*>(outPtr),
            state->frame_samples,
            0);
    } else {
        jsize pktLen = env->GetArrayLength(packet);
        if (offset < 0 || offset > pktLen || length > pktLen - offset) {
            env->ReleaseShortArrayElements(pcmOut, outPtr, JNI_ABORT);
            return -4;
        }
        jbyte* pktPtr = env->GetByteArrayElements(packet, nullptr);
        if (!pktPtr) {
            env->ReleaseShortArrayElements(pcmOut, outPtr, JNI_ABORT);
            return -5;
        }
        decoded = opus_decode(
            state->decoder,
            reinterpret_cast<const unsigned char*>(pktPtr + offset),
            length,
            reinterpret_cast<opus_int16*>(outPtr),
            state->frame_samples,
            decodeFec ? 1 : 0);
        env->ReleaseByteArrayElements(packet, pktPtr, JNI_ABORT);
    }

    env->ReleaseShortArrayElements(pcmOut, outPtr, decoded >= 0 ? 0 : JNI_ABORT);
    return decoded;
}

JNIEXPORT void JNICALL
Java_in_dev_duosound_audio_OpusDecoder_nativeReset(
    JNIEnv* /*env*/, jobject /*thiz*/, jlong handle) {
    auto* state = reinterpret_cast<DecoderState*>(handle);
    if (state && state->decoder) {
        opus_decoder_ctl(state->decoder, OPUS_RESET_STATE);
    }
}

JNIEXPORT void JNICALL
Java_in_dev_duosound_audio_OpusDecoder_nativeDestroy(
    JNIEnv* /*env*/, jobject /*thiz*/, jlong handle) {
    auto* state = reinterpret_cast<DecoderState*>(handle);
    if (state) {
        if (state->decoder) {
            opus_decoder_destroy(state->decoder);
            state->decoder = nullptr;
        }
        delete state;
    }
}

}  // extern "C"
