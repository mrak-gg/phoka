// Smallest useful wrapper around FFmpeg's VA-API decoding (Intel and AMD on Linux).
// C, because AVCodecContext must be set up through its struct.
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/log.h>
#include <string.h>

struct decoder { AVCodecContext *codec; AVPacket *packet; AVFrame *gpu, *cpu; };
struct picture { const uint8_t *y, *uv; int pitch, uv_pitch, w, h; int64_t id; };

static enum AVPixelFormat only_vaapi(AVCodecContext *c, const enum AVPixelFormat *f) {
    (void)c;
    for (; *f != AV_PIX_FMT_NONE; f++) if (*f == AV_PIX_FMT_VAAPI) return *f;
    return AV_PIX_FMT_NONE;
}

void phoka_vaapi_close(struct decoder *d) {
    avcodec_free_context(&d->codec);
    av_packet_free(&d->packet);
    av_frame_free(&d->gpu);
    av_frame_free(&d->cpu);
    av_free(d);
}

struct decoder *phoka_vaapi_open(int *error) {
    av_log_set_level(AV_LOG_ERROR);
    struct decoder *d = av_mallocz(sizeof *d);
    const AVCodec *codec = avcodec_find_decoder_by_name("h264");
    *error = AVERROR(ENOMEM);
    if (!d) return NULL;
    if (codec && (d->codec = avcodec_alloc_context3(codec)) && (d->packet = av_packet_alloc()) && (d->gpu = av_frame_alloc()) && (d->cpu = av_frame_alloc())) {
        d->codec->get_format = only_vaapi;
        d->codec->flags |= AV_CODEC_FLAG_LOW_DELAY;
        d->codec->thread_count = 1;
        *error = av_hwdevice_ctx_create(&d->codec->hw_device_ctx, AV_HWDEVICE_TYPE_VAAPI, NULL, NULL, 0);
        if (*error >= 0 && (*error = avcodec_open2(d->codec, codec, NULL)) >= 0) return d;
    }
    phoka_vaapi_close(d);
    return NULL;
}

// 1 with a picture that stays valid until the next call, 0 without, negative on error.
int phoka_vaapi_decode(struct decoder *d, const uint8_t *data, int size, int64_t id, struct picture *out) {
    int e = av_new_packet(d->packet, size);
    if (e < 0) return e;
    memcpy(d->packet->data, data, size);
    d->packet->pts = id;
    e = avcodec_send_packet(d->codec, d->packet);
    av_packet_unref(d->packet);
    if (e < 0) return e;
    int found = 0;
    while ((e = avcodec_receive_frame(d->codec, d->gpu)) >= 0) {
        if (d->gpu->format != AV_PIX_FMT_VAAPI) return AVERROR(ENOSYS);
        av_frame_unref(d->cpu);
        d->cpu->format = AV_PIX_FMT_NV12;
        if ((e = av_hwframe_transfer_data(d->cpu, d->gpu, 0)) < 0) return e;
        // Cropping (1088 to 1080 lines) is on the decoded frame; phones only crop right and bottom.
        *out = (struct picture){d->cpu->data[0], d->cpu->data[1], d->cpu->linesize[0], d->cpu->linesize[1], d->gpu->width, d->gpu->height, d->gpu->pts};
        found = 1;
    }
    return e == AVERROR(EAGAIN) ? found : e;
}
