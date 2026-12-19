/*
 * A small C interface over FFmpeg's H.264, HEVC and AV1 decoders with their
 * D3D11VA hwaccels, for hestia-media's Windows hardware decoder. FFmpeg's
 * structures stay on this side, compiled against the very headers of the
 * static FFmpeg Hestia links (scripts/build-ffmpeg-windows.sh), so the Rust
 * side needs no bindings to them.
 *
 * Each access unit goes in, and its picture comes out of the same call
 * (low delay, one decoding thread: hosts send no B-frames), copied from the
 * GPU into memory as NV12. Only the hardware path decodes: when the GPU
 * cannot, the call fails instead of falling back to FFmpeg's software
 * decoding.
 */
#define COBJMACROS
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavutil/error.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libavutil/pixdesc.h>

#include <dxgi.h>

/* Bumped whenever a signature or HestiaFfPicture changes. */
#define HESTIA_FF_ABI 1

enum { HESTIA_FF_H264 = 0, HESTIA_FF_HEVC = 1, HESTIA_FF_AV1 = 2 };
enum { HESTIA_FF_NV12 = 0, HESTIA_FF_P010 = 1 };

typedef struct HestiaFfPicture {
    /* Luma, then interleaved chroma; valid until the next call. */
    const uint8_t *data[2];
    int32_t stride[2];
    uint32_t width;
    uint32_t height;
    uint32_t format;
    /* AVColorRange, AVColorPrimaries, AVColorTransferCharacteristic and
     * AVColorSpace values from the bitstream. */
    uint32_t range;
    uint32_t primaries;
    uint32_t transfer;
    uint32_t matrix;
} HestiaFfPicture;

typedef struct HestiaFf {
    AVBufferRef *device;
    AVCodecContext *ctx;
    AVPacket *packet;
    AVFrame *hw;
    AVFrame *sw;
    char error[256];
    char adapter[128];
} HestiaFf;

uint32_t hestia_ff_abi(void) { return HESTIA_FF_ABI; }

static int fail(HestiaFf *ff, const char *what, int err) {
    char reason[AV_ERROR_MAX_STRING_SIZE] = {0};
    av_strerror(err, reason, sizeof reason);
    snprintf(ff->error, sizeof ff->error, "%s: %s", what, reason);
    return -1;
}

/* Hardware pictures only: never FFmpeg's software path. */
static enum AVPixelFormat get_format(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    (void)ctx;
    for (const enum AVPixelFormat *f = formats; *f != AV_PIX_FMT_NONE; f++) {
        if (*f == AV_PIX_FMT_D3D11)
            return *f;
    }
    return AV_PIX_FMT_NONE;
}

/* The decoding GPU's name, as DXGI gives it. */
static void adapter_name(HestiaFf *ff) {
    AVHWDeviceContext *device = (AVHWDeviceContext *)ff->device->data;
    AVD3D11VADeviceContext *d3d11 = device->hwctx;
    IDXGIDevice *dxgi = NULL;
    IDXGIAdapter *adapter = NULL;
    DXGI_ADAPTER_DESC desc;
    snprintf(ff->adapter, sizeof ff->adapter, "Direct3D 11 device");
    if (FAILED(ID3D11Device_QueryInterface(d3d11->device, &IID_IDXGIDevice, (void **)&dxgi)))
        return;
    if (SUCCEEDED(IDXGIDevice_GetAdapter(dxgi, &adapter))) {
        if (SUCCEEDED(IDXGIAdapter_GetDesc(adapter, &desc)))
            WideCharToMultiByte(CP_UTF8, 0, desc.Description, -1, ff->adapter, sizeof ff->adapter, NULL, NULL);
        IDXGIAdapter_Release(adapter);
    }
    IDXGIDevice_Release(dxgi);
}

void hestia_ff_close(HestiaFf *ff) {
    if (!ff)
        return;
    avcodec_free_context(&ff->ctx);
    av_buffer_unref(&ff->device);
    av_packet_free(&ff->packet);
    av_frame_free(&ff->hw);
    av_frame_free(&ff->sw);
    free(ff);
}

/*
 * Opens a decoder for `codec` on DXGI adapter `adapter` (-1: the default
 * one). Returns NULL with the reason in `error` (of `error_len` bytes).
 */
HestiaFf *hestia_ff_open(uint32_t codec, int32_t adapter, char *error, size_t error_len) {
    static const enum AVCodecID ids[] = {AV_CODEC_ID_H264, AV_CODEC_ID_HEVC, AV_CODEC_ID_AV1};
    HestiaFf *ff;
    const AVCodec *decoder;
    char index[16];
    int err;

    if (codec > HESTIA_FF_AV1) {
        snprintf(error, error_len, "unknown codec %u", codec);
        return NULL;
    }
    ff = calloc(1, sizeof *ff);
    if (!ff) {
        snprintf(error, error_len, "out of memory");
        return NULL;
    }
    decoder = avcodec_find_decoder(ids[codec]);
    ff->packet = av_packet_alloc();
    ff->hw = av_frame_alloc();
    ff->sw = av_frame_alloc();
    if (!decoder || !ff->packet || !ff->hw || !ff->sw) {
        snprintf(error, error_len, "FFmpeg was built without this decoder");
        hestia_ff_close(ff);
        return NULL;
    }
    snprintf(index, sizeof index, "%d", adapter);
    err = av_hwdevice_ctx_create(&ff->device, AV_HWDEVICE_TYPE_D3D11VA, adapter >= 0 ? index : NULL, NULL, 0);
    if (err < 0) {
        fail(ff, "no Direct3D 11 video device", err);
        snprintf(error, error_len, "%s", ff->error);
        hestia_ff_close(ff);
        return NULL;
    }
    adapter_name(ff);
    ff->ctx = avcodec_alloc_context3(decoder);
    if (!ff->ctx) {
        snprintf(error, error_len, "out of memory");
        hestia_ff_close(ff);
        return NULL;
    }
    ff->ctx->hw_device_ctx = av_buffer_ref(ff->device);
    ff->ctx->get_format = get_format;
    /* Every picture out of the call that fed it. Frame threads would hold
     * each one back by a frame per thread. */
    ff->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    ff->ctx->thread_count = 1;
    /* Hosts may exceed the level a driver lists; the GPU decodes them. */
    ff->ctx->hwaccel_flags |= AV_HWACCEL_FLAG_IGNORE_LEVEL;
    err = avcodec_open2(ff->ctx, decoder, NULL);
    if (err < 0) {
        fail(ff, "cannot open the decoder", err);
        snprintf(error, error_len, "%s", ff->error);
        hestia_ff_close(ff);
        return NULL;
    }
    return ff;
}

const char *hestia_ff_error(const HestiaFf *ff) { return ff->error; }

const char *hestia_ff_adapter(const HestiaFf *ff) { return ff->adapter; }

/* Forgets references and pending output (before a recovery keyframe). */
void hestia_ff_flush(HestiaFf *ff) { avcodec_flush_buffers(ff->ctx); }

/*
 * Decodes one access unit. Returns 1 with `out` filled, 0 when no picture
 * came out for it, -1 on failure (hestia_ff_error says why).
 */
int hestia_ff_decode(HestiaFf *ff, const uint8_t *data, size_t len, HestiaFfPicture *out) {
    int err, pictures = 0;

    /* Not reference counted: FFmpeg copies it into a padded buffer. */
    ff->packet->data = (uint8_t *)data;
    ff->packet->size = (int)len;
    err = avcodec_send_packet(ff->ctx, ff->packet);
    ff->packet->data = NULL;
    ff->packet->size = 0;
    if (err < 0)
        return fail(ff, "decoding failed", err);
    /* One picture per access unit; should a burst ever give more, the
     * newest one is the one to show. */
    for (;;) {
        av_frame_unref(ff->hw);
        err = avcodec_receive_frame(ff->ctx, ff->hw);
        if (err == AVERROR(EAGAIN))
            break;
        if (err < 0)
            return fail(ff, "decoding failed", err);
        if (ff->hw->format != AV_PIX_FMT_D3D11) {
            snprintf(ff->error, sizeof ff->error, "the decoder gave a %s picture, not a Direct3D 11 one",
                     av_get_pix_fmt_name(ff->hw->format));
            return -1;
        }
        av_frame_unref(ff->sw);
        err = av_hwframe_transfer_data(ff->sw, ff->hw, 0);
        if (err < 0)
            return fail(ff, "copying the picture from the GPU failed", err);
        pictures++;
    }
    if (!pictures)
        return 0;
    if (ff->sw->format != AV_PIX_FMT_NV12 && ff->sw->format != AV_PIX_FMT_P010) {
        snprintf(ff->error, sizeof ff->error, "unexpected %s picture", av_get_pix_fmt_name(ff->sw->format));
        return -1;
    }
    out->data[0] = ff->sw->data[0];
    out->data[1] = ff->sw->data[1];
    out->stride[0] = ff->sw->linesize[0];
    out->stride[1] = ff->sw->linesize[1];
    out->width = (uint32_t)ff->sw->width;
    out->height = (uint32_t)ff->sw->height;
    out->format = ff->sw->format == AV_PIX_FMT_P010 ? HESTIA_FF_P010 : HESTIA_FF_NV12;
    out->range = (uint32_t)ff->hw->color_range;
    out->primaries = (uint32_t)ff->hw->color_primaries;
    out->transfer = (uint32_t)ff->hw->color_trc;
    out->matrix = (uint32_t)ff->hw->colorspace;
    return 1;
}
