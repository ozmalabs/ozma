// SPDX-License-Identifier: AGPL-3.0-only
#include <libavcodec/avcodec.h>
#include <libavutil/opt.h>
#include <string.h>

typedef struct {
    AVCodecContext *ctx;
    AVFrame *frame;
    AVPacket *packet;
    int64_t next_pts;
} Nvenc;

void oz_nvenc_free(Nvenc *e) {
    if (!e) return;
    av_packet_free(&e->packet);
    av_frame_free(&e->frame);
    avcodec_free_context(&e->ctx);
    av_free(e);
}

int oz_nvenc_open(uint8_t index, uint32_t w, uint32_t h, uint32_t fps,
                  uint32_t kbps, Nvenc **out) {
    if (w < 2 || w > 1920 || w % 2 || h < 2 || h > 1080 || h % 2 ||
        fps < 1 || fps > 60 || kbps < 1 || kbps > 100000) return AVERROR(EINVAL);

    const AVCodec *codec = avcodec_find_encoder_by_name("h264_nvenc");
    if (!codec) return AVERROR_ENCODER_NOT_FOUND;
    int rc = AVERROR(ENOMEM);
    Nvenc *e = av_mallocz(sizeof(*e));
    if (!e) return rc;
    AVCodecContext *c = e->ctx = avcodec_alloc_context3(codec);
    AVFrame *f = e->frame = av_frame_alloc();
    e->packet = av_packet_alloc();
    if (!c || !f || !e->packet) goto fail;

    f->width = c->width = w;
    f->height = c->height = h;
    f->format = c->pix_fmt = AV_PIX_FMT_YUV420P;
    const int hd = h >= 720 || w >= 1280;
    f->color_range = c->color_range = AVCOL_RANGE_MPEG;
    f->colorspace = c->colorspace = hd ? AVCOL_SPC_BT709 : AVCOL_SPC_SMPTE170M;
    f->color_primaries = c->color_primaries = hd ? AVCOL_PRI_BT709 : AVCOL_PRI_SMPTE170M;
    f->color_trc = c->color_trc = hd ? AVCOL_TRC_BT709 : AVCOL_TRC_SMPTE170M;
    c->time_base = (AVRational){1, fps};
    c->framerate = (AVRational){fps, 1};
    c->bit_rate = c->rc_min_rate = c->rc_max_rate = kbps * 1000;
    c->rc_buffer_size = (kbps * 1000 + fps - 1) / fps;
    c->gop_size = 2 * fps;
    c->max_b_frames = 0;
    // NVENC repeats SPS/PPS in-band when global headers are disabled.
    c->flags = (c->flags | AV_CODEC_FLAG_LOW_DELAY) & ~AV_CODEC_FLAG_GLOBAL_HEADER;
    rc = av_opt_set_int(c->priv_data, "gpu", index, 0);
    if (rc < 0) goto fail;
    static const char *const opts[][2] = {
        {"preset", "p1"}, {"tune", "ull"}, {"rc", "cbr"}, {"zerolatency", "1"},
        {"rc-lookahead", "0"}, {"delay", "0"}, {"forced-idr", "1"},
    };
    for (size_t i = 0; i < sizeof(opts) / sizeof(opts[0]); ++i) {
        rc = av_opt_set(c->priv_data, opts[i][0], opts[i][1], 0);
        if (rc < 0) goto fail;
    }
    rc = av_frame_get_buffer(f, 32);
    if (rc < 0) goto fail;
    rc = avcodec_open2(c, codec, NULL);
    if (rc < 0) goto fail;
    *out = e;
    return 0;
fail:
    oz_nvenc_free(e);
    return rc;
}

// Inspect Annex B start codes up to the first slice. A key AU must stand alone.
static int valid_au(const AVPacket *pkt, int require_key) {
    const uint8_t *p = pkt->data;
    const int key = !!(pkt->flags & AV_PKT_FLAG_KEY);
    if (!p || pkt->size < 4 || pkt->size > 8 * 1024 * 1024 ||
        (pkt->flags & AV_PKT_FLAG_CORRUPT) || (require_key && !key)) return 0;
    int started = 0, sps = 0, pps = 0;
    for (int i = 0; i + 3 < pkt->size; ++i) {
        if (p[i] || p[i+1] || p[i+2] != 1) {
            if (!started && p[i]) return 0;
            continue;
        }
        started = 1;
        i += 3;
        switch (p[i] & 31) {
        case 7: sps = 1; break;
        case 8: pps = sps; break;
        case 5: return key && pps;
        case 1: return !key;
        }
    }
    return 0;
}

int oz_nvenc_encode(Nvenc *e, const uint8_t *src, size_t len, int force,
                    const uint8_t **out) {
    AVFrame *f = e->frame;
    AVPacket *pkt = e->packet;
    if (len != (size_t)f->width * f->height * 3 / 2) return AVERROR(EINVAL);
    if (e->next_pts == INT64_MAX) return AVERROR(EOVERFLOW);
    int rc = av_frame_make_writable(f);
    if (rc < 0) return rc;
    for (int plane = 0; plane < 3; ++plane) {
        int w = f->width >> (plane != 0), h = f->height >> (plane != 0);
        for (int y = 0; y < h; ++y) {
            memcpy(f->data[plane] + (size_t)y * f->linesize[plane], src, w);
            src += w;
        }
    }
    int key = force || e->next_pts == 0;
    f->pict_type = key ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
    f->pts = e->next_pts;
    rc = avcodec_send_frame(e->ctx, f);
    if (rc < 0) return rc;
    ++e->next_pts;
    rc = avcodec_receive_packet(e->ctx, pkt);
    if (rc < 0) return rc;
    if (pkt->pts != f->pts || !valid_au(pkt, key)) return AVERROR_INVALIDDATA;
    // Borrowed until the next receive or destruction of the encoder.
    *out = pkt->data;
    return pkt->size;
}
