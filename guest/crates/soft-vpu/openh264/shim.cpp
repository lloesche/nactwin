// Minimal C wrapper around OpenH264's single-threaded H.264 decoder (no exceptions/RTTI).

#include <climits>
#include <cstdint>
#include <cstring>
#include "codec_api.h"

extern "C" {

struct OpenH264Frame {
    const uint8_t* y;
    const uint8_t* u;
    const uint8_t* v;
    int width;
    int height;
    int stride_y;
    int stride_uv;
    int decoding_state;
    uint64_t slot_tag;
};

void* openh264_shim_create(void) {
    ISVCDecoder* dec = nullptr;
    if (WelsCreateDecoder(&dec) != 0 || !dec) {
        return nullptr;
    }
    // Must be set BEFORE Initialize(): calling NUM_OF_THREADS afterwards re-allocates contexts.
    int threads = 0; // 0 = single-threaded synchronous (no worker threads)
    dec->SetOption(DECODER_OPTION_NUM_OF_THREADS, &threads);
    int trace = WELS_LOG_QUIET;
    dec->SetOption(DECODER_OPTION_TRACE_LEVEL, &trace);

    SDecodingParam param;
    std::memset(&param, 0, sizeof(param));
    param.sVideoProperty.eVideoBsType = VIDEO_BITSTREAM_AVC;
    param.bParseOnly = false;
    param.uiTargetDqLayer = UCHAR_MAX;
    param.eEcActiveIdc = ERROR_CON_DISABLE;
    if (dec->Initialize(&param) != 0) {
        WelsDestroyDecoder(dec);
        return nullptr;
    }
    return dec;
}

void openh264_shim_destroy(void* ctx) {
    if (!ctx) return;
    ISVCDecoder* dec = static_cast<ISVCDecoder*>(ctx);
    dec->Uninitialize();
    WelsDestroyDecoder(dec);
}

static int fill_frame(DECODING_STATE st, uint8_t* yuv[3], const SBufferInfo& info, OpenH264Frame* out) {
    out->decoding_state = static_cast<int>(st);
    out->slot_tag = info.uiOutYuvTimeStamp;
    if (info.iBufferStatus != 1 || !yuv[0] || !yuv[1] || !yuv[2]) {
        return 0;
    }
    out->y = yuv[0];
    out->u = yuv[1];
    out->v = yuv[2];
    out->width = info.UsrData.sSystemBuffer.iWidth;
    out->height = info.UsrData.sSystemBuffer.iHeight;
    out->stride_y = info.UsrData.sSystemBuffer.iStride[0];
    out->stride_uv = info.UsrData.sSystemBuffer.iStride[1];
    return 1;
}

int openh264_shim_decode(
    void* ctx,
    const uint8_t* data,
    int len,
    uint64_t slot_tag,
    OpenH264Frame* out
) {
    if (!ctx || !data || len <= 0 || !out) return -1;
    ISVCDecoder* dec = static_cast<ISVCDecoder*>(ctx);
    uint8_t* yuv[3] = {nullptr, nullptr, nullptr};
    SBufferInfo info;
    std::memset(&info, 0, sizeof(info));
    info.uiInBsTimeStamp = slot_tag;
    DECODING_STATE st = dec->DecodeFrameNoDelay(data, len, yuv, &info);
    return fill_frame(st, yuv, info, out);
}

int openh264_shim_flush(void* ctx, OpenH264Frame* out) {
    if (!ctx || !out) return -1;
    ISVCDecoder* dec = static_cast<ISVCDecoder*>(ctx);
    uint8_t* yuv[3] = {nullptr, nullptr, nullptr};
    SBufferInfo info;
    std::memset(&info, 0, sizeof(info));
    DECODING_STATE st = dec->FlushFrame(yuv, &info);
    return fill_frame(st, yuv, info, out);
}

void openh264_shim_reset(void* ctx) {
    if (!ctx) return;
    ISVCDecoder* dec = static_cast<ISVCDecoder*>(ctx);
    // Drain and discard any buffered/reordered pictures so old frames cannot appear after a seek.
    for (int i = 0; i < 32; ++i) {
        uint8_t* yuv[3] = {nullptr, nullptr, nullptr};
        SBufferInfo info;
        std::memset(&info, 0, sizeof(info));
        dec->FlushFrame(yuv, &info);
        if (info.iBufferStatus != 1) break;
    }
}

} // extern "C"
