// SPDX-License-Identifier: AGPL-3.0-only
#include <libavcodec/avcodec.h>
#include <string.h>

typedef struct {
    AVCodecContext *ctx;
    AVPacket *packet;
    AVFrame *frame;
} Decoder;

void oz_avc_free(Decoder *d) {
    if (!d) return;
    av_frame_free(&d->frame);
    av_packet_free(&d->packet);
    avcodec_free_context(&d->ctx);
    av_free(d);
}

Decoder *oz_avc_open(void) {
    const AVCodec *codec = avcodec_find_decoder_by_name("h264");
    if (!codec) return NULL;
    Decoder *d = av_mallocz(sizeof(*d));
    if (!d) return NULL;
    d->ctx = avcodec_alloc_context3(codec);
    d->packet = av_packet_alloc();
    d->frame = av_frame_alloc();
    if (!d->ctx || !d->packet || !d->frame) goto fail;
    d->ctx->thread_count = 1;
    d->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    d->ctx->err_recognition = AV_EF_EXPLODE;
    d->ctx->max_pixels = 1920 * 1088;
    if (avcodec_open2(d->ctx, codec, NULL) < 0) goto fail;
    return d;
fail:
    oz_avc_free(d);
    return NULL;
}

// One complete low-delay AU. Reject delayed output instead of mislabelling it.
int oz_avc_decode(Decoder *d, const uint8_t *data, int len, int64_t tag, int *w, int *h) {
    AVFrame *f = d->frame;
    av_frame_unref(f);
    if (av_new_packet(d->packet, len) < 0) return -1;
    memcpy(d->packet->data, data, len);
    d->packet->pts = d->packet->dts = tag;
    int rc = avcodec_send_packet(d->ctx, d->packet);
    av_packet_unref(d->packet);
    if (rc < 0 || avcodec_receive_frame(d->ctx, f) < 0 || f->pts != tag ||
        f->format != AV_PIX_FMT_YUV420P || f->decode_error_flags ||
        (f->flags & AV_FRAME_FLAG_CORRUPT) || d->ctx->has_b_frames ||
        f->width < 2 || f->height < 2 || f->width > 1920 || f->height > 1080 ||
        f->width % 2 || f->height % 2) return -1;
    *w = f->width;
    *h = f->height;
    return 0;
}

int oz_avc_copy(Decoder *d, int plane, uint8_t *dst, size_t len) {
    AVFrame *f = d->frame;
    int w = f->width >> (plane != 0), h = f->height >> (plane != 0);
    if (plane < 0 || plane > 2 || !f->data[plane] || f->linesize[plane] < w ||
        len != (size_t)w * h) return -1;
    for (int y = 0; y < h; ++y)
        memcpy(dst + y * w, f->data[plane] + (size_t)y * f->linesize[plane], w);
    return 0;
}
