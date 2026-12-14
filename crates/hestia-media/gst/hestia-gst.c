// H.264 through GStreamer's hardware decoders, for Linux boards without
// VA-API: V4L2 stateless and stateful drivers (Raspberry Pi, Rockchip,
// Allwinner, i.MX...) and Rockchip MPP. Built as its own library
// (scripts/build-gst-decoder.sh) and opened at run time by
// hestia-media/src/gst_decoder.rs, so neither GStreamer nor a board's
// plugins are dependencies of the app. Keep HESTIA_GST_ABI and the decoder
// table in step with that file.
//
// Streams are Annex B access units without B-frames, so each picture must
// come out before the next access unit goes in. A decoder that holds
// pictures back fails the check and the app keeps OpenH264. Pictures leave
// as NV12 (what most hardware decoders write, so videoconvert passes them
// through) or I420.
#include <gst/app/gstappsink.h>
#include <gst/app/gstappsrc.h>
#include <gst/video/video.h>
#include <stdint.h>
#include <stdio.h>

#define HESTIA_GST_ABI 1

typedef struct {
    // NV12: Y and UV in the first two; I420: Y, U and V.
    const uint8_t *data[3];
    int32_t stride[3];
    uint32_t width, height;
    uint32_t nv12;
} HestiaGstPicture;

typedef struct {
    GstElement *pipeline, *src, *sink;
    GstBus *bus;
    GstClockTime period;
    uint64_t frames;
    // The picture handed out by the last decode, mapped until the next call.
    GstSample *sample;
    GstVideoFrame frame;
    char error[256];
} Decoder;

// A fixed table keeps pipeline descriptions out of the ABI. The last two
// are FFmpeg's software decoder, giving I420 and NV12, to test this library
// on any machine; the app only offers the hardware ones.
static const struct {
    const char *factory, *element;
} DECODERS[] = {
    {"v4l2slh264dec", "v4l2slh264dec"},
    {"v4l2h264dec", "v4l2h264dec"},
    {"mppvideodec", "mppvideodec"},
    {"avdec_h264", "avdec_h264 max-threads=1"},
    {"avdec_h264", "avdec_h264 max-threads=1 ! videoconvert ! video/x-raw,format=NV12"},
};

uint32_t hestia_gst_abi(void) { return HESTIA_GST_ABI; }

static void release(Decoder *d) {
    if (d->sample) {
        gst_video_frame_unmap(&d->frame);
        gst_sample_unref(d->sample);
        d->sample = NULL;
    }
}

// Collect what the pipeline reported. Without a main loop, nothing else
// empties the bus.
static int failed(Decoder *d) {
    int error = 0;
    GstMessage *msg;
    while ((msg = gst_bus_pop(d->bus))) {
        if (GST_MESSAGE_TYPE(msg) == GST_MESSAGE_ERROR && !error) {
            GError *err = NULL;
            gst_message_parse_error(msg, &err, NULL);
            snprintf(d->error, sizeof d->error, "%s", err ? err->message : "pipeline error");
            g_clear_error(&err);
            error = 1;
        }
        gst_message_unref(msg);
    }
    return error;
}

void hestia_gst_close(Decoder *d) {
    if (!d) return;
    release(d);
    if (d->pipeline) gst_element_set_state(d->pipeline, GST_STATE_NULL);
    gst_clear_object(&d->bus);
    gst_clear_object(&d->src);
    gst_clear_object(&d->sink);
    gst_clear_object(&d->pipeline);
    g_free(d);
}

const char *hestia_gst_error(const Decoder *d) { return d->error; }

// NULL when GStreamer or the decoder's plugin is missing.
Decoder *hestia_gst_open(uint32_t backend, uint32_t fps) {
    if (backend >= G_N_ELEMENTS(DECODERS) || !fps || !gst_init_check(NULL, NULL, NULL))
        return NULL;
    GstElementFactory *factory = gst_element_factory_find(DECODERS[backend].factory);
    if (!factory) return NULL;
    gst_object_unref(factory);
    gchar *description = g_strdup_printf(
        "appsrc name=input is-live=true format=time "
        "caps=video/x-h264,stream-format=byte-stream,alignment=au,framerate=%u/1 "
        "! h264parse ! %s ! videoconvert ! video/x-raw,format={NV12,I420} "
        "! appsink name=output sync=false max-buffers=1 enable-last-sample=false",
        fps, DECODERS[backend].element);
    GError *err = NULL;
    GstElement *pipeline = gst_parse_launch(description, &err);
    g_free(description);
    if (err || !pipeline) {
        g_clear_error(&err);
        gst_clear_object(&pipeline);
        return NULL;
    }
    Decoder *d = g_new0(Decoder, 1);
    d->pipeline = pipeline;
    d->period = GST_SECOND / fps;
    d->bus = gst_element_get_bus(pipeline);
    d->src = gst_bin_get_by_name(GST_BIN(pipeline), "input");
    d->sink = gst_bin_get_by_name(GST_BIN(pipeline), "output");
    if (!d->bus || !d->src || !d->sink
        || gst_element_set_state(pipeline, GST_STATE_PLAYING) == GST_STATE_CHANGE_FAILURE) {
        hestia_gst_close(d);
        return NULL;
    }
    return d;
}

// 1: `out` holds the picture until the next call; 0: nothing came out in
// time; -1: an error (see hestia_gst_error).
int hestia_gst_decode(Decoder *d, const uint8_t *data, size_t len, HestiaGstPicture *out) {
    release(d);
    // A picture that missed its deadline would otherwise come out for the
    // next access unit, and every picture after it one frame late.
    GstSample *stale;
    while ((stale = gst_app_sink_try_pull_sample(GST_APP_SINK(d->sink), 0)))
        gst_sample_unref(stale);
    GstBuffer *buf = gst_buffer_new_allocate(NULL, len, NULL);
    if (!buf) {
        snprintf(d->error, sizeof d->error, "out of memory");
        return -1;
    }
    gst_buffer_fill(buf, 0, data, len);
    GST_BUFFER_PTS(buf) = d->frames * d->period;
    GST_BUFFER_DURATION(buf) = d->period;
    if (gst_app_src_push_buffer(GST_APP_SRC(d->src), buf) != GST_FLOW_OK) {
        snprintf(d->error, sizeof d->error, "the pipeline refused input");
        return -1;
    }
    // The first picture waits for the pipeline to negotiate.
    GstSample *sample = gst_app_sink_try_pull_sample(GST_APP_SINK(d->sink),
                                                     (d->frames++ ? 100 : 1000) * GST_MSECOND);
    if (failed(d)) {
        if (sample) gst_sample_unref(sample);
        return -1;
    }
    if (!sample) return 0;
    GstVideoInfo info;
    if (!gst_video_info_from_caps(&info, gst_sample_get_caps(sample))
        || (GST_VIDEO_INFO_FORMAT(&info) != GST_VIDEO_FORMAT_I420
            && GST_VIDEO_INFO_FORMAT(&info) != GST_VIDEO_FORMAT_NV12)
        || !gst_video_frame_map(&d->frame, &info, gst_sample_get_buffer(sample), GST_MAP_READ)) {
        snprintf(d->error, sizeof d->error, "unexpected picture format");
        gst_sample_unref(sample);
        return -1;
    }
    d->sample = sample;
    unsigned planes = GST_VIDEO_FRAME_N_PLANES(&d->frame);
    for (unsigned i = 0; i < 3; ++i) {
        out->data[i] = i < planes ? GST_VIDEO_FRAME_PLANE_DATA(&d->frame, i) : NULL;
        out->stride[i] = i < planes ? GST_VIDEO_FRAME_PLANE_STRIDE(&d->frame, i) : 0;
    }
    out->nv12 = GST_VIDEO_FRAME_FORMAT(&d->frame) == GST_VIDEO_FORMAT_NV12;
    out->width = GST_VIDEO_FRAME_WIDTH(&d->frame);
    out->height = GST_VIDEO_FRAME_HEIGHT(&d->frame);
    return 1;
}
