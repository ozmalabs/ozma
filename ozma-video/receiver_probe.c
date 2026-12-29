// SPDX-License-Identifier: AGPL-3.0-only
// Replay only the local avc_receiver fixture. Require immediate owned I420.
#define _POSIX_C_SOURCE 200809L
#include <libavcodec/avcodec.h>
#include <libavutil/intreadwrite.h>
#include <libavutil/opt.h>
#include <libavutil/hwcontext.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

enum { W = 1920, H = 1080, SIZE = W * H * 3 / 2, N = 24 };

static int64_t now_us(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) abort();
    return (int64_t)t.tv_sec * 1000000 + t.tv_nsec / 1000;
}

static int pack(const AVFrame *f, uint8_t *out) {
    if (f->width != W || f->height != H || f->decode_error_flags ||
        (f->flags & AV_FRAME_FLAG_CORRUPT)) return 0;
    if (f->format != AV_PIX_FMT_YUV420P && f->format != AV_PIX_FMT_NV12) return 0;
    for (int y = 0; y < H; ++y)
        memcpy(out + y * W, f->data[0] + y * f->linesize[0], W);
    uint8_t *u = out + W * H, *v = u + W * H / 4;
    for (int y = 0; y < H / 2; ++y, u += W / 2, v += W / 2) {
        const uint8_t *row = f->data[1] + y * f->linesize[1];
        if (f->format == AV_PIX_FMT_NV12) {
            for (int x = 0; x < W / 2; ++x) {
                u[x] = row[x * 2];
                v[x] = row[x * 2 + 1];
            }
        } else {
            memcpy(u, row, W / 2);
            memcpy(v, f->data[2] + y * f->linesize[2], W / 2);
        }
    }
    return 1;
}

static enum AVPixelFormat cuda_only(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    (void)ctx;
    for (; *formats != AV_PIX_FMT_NONE; ++formats)
        if (*formats == AV_PIX_FMT_CUDA) return *formats;
    return AV_PIX_FMT_NONE;
}

int main(int argc, char **argv) {
    if (argc != 4 || atoi(argv[3]) < 1) return 1;
    int gpu = !strcmp(argv[2], "cuvid0") || !strcmp(argv[2], "cuvid1");
    int reuse = !strcmp(argv[2], "reuse0") || !strcmp(argv[2], "reuse1");
    int cuda = reuse || !strcmp(argv[2], "cuda0") || !strcmp(argv[2], "cuda1");
    if (!gpu && !cuda && strcmp(argv[2], "ffmpeg")) return 1;
    const AVCodec *codec = avcodec_find_decoder_by_name(gpu ? "h264_cuvid" : "h264");
    FILE *file = fopen(argv[1], "rb");
    AVPacket *packets[N];
    uint8_t *reference = malloc(N * SIZE), key[N];
    if (!file || !codec || !reference) return 2;
    for (int i = 0; i < N; ++i) {
        uint8_t head[5];
        if (fread(head, 1, 5, file) != 5) return 3;
        unsigned n = AV_RB32(head);
        packets[i] = av_packet_alloc();
        if (!packets[i] || !n || n > 8388608 || av_new_packet(packets[i], n) < 0 ||
            fread(packets[i]->data, 1, n, file) != n ||
            fread(reference + i * SIZE, 1, SIZE, file) != SIZE) return 4;
        key[i] = head[4];
        packets[i]->pts = packets[i]->dts = i;
        if (key[i]) packets[i]->flags |= AV_PKT_FLAG_KEY;
    }
    if (fgetc(file) != EOF) return 5;
    fclose(file);
    AVBufferRef *device = NULL;
    if (reuse) {
        int64_t start = now_us();
        if (av_hwdevice_ctx_create(&device, AV_HWDEVICE_TYPE_CUDA, argv[2] + 5, NULL, 0) < 0) return 7;
        fprintf(stderr, "%s device_us=%" PRId64 "\n", argv[2], now_us() - start);
    }
    puts("provider,run,seq,key,open_us,decode_us");
    for (int run = 0; run < atoi(argv[3]); ++run) {
        int64_t start = now_us();
        AVCodecContext *ctx = avcodec_alloc_context3(codec);
        AVFrame *f = av_frame_alloc();
        AVFrame *host = av_frame_alloc();
        if (!ctx || !f || !host) return 6;
        if (cuda) {
            ctx->get_format = cuda_only;
            if (reuse) {
                ctx->hw_device_ctx = av_buffer_ref(device);
                if (!ctx->hw_device_ctx) return 7;
            } else if (av_hwdevice_ctx_create(&ctx->hw_device_ctx, AV_HWDEVICE_TYPE_CUDA,
                                       argv[2] + 4, NULL, 0) < 0) return 7;
        }
        ctx->thread_count = 1;
        ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
        ctx->pkt_timebase = (AVRational){1, 30};
        if (gpu && av_opt_set(ctx->priv_data, "gpu", argv[2] + 5, 0) < 0) return 7;
        if (avcodec_open2(ctx, codec, NULL) < 0) return 8;
        int64_t open = now_us() - start;
        for (int i = 0; i < N; ++i) {
            start = now_us();
            int status = avcodec_send_packet(ctx, packets[i]);
            if (status >= 0) status = avcodec_receive_frame(ctx, f);
            if (status < 0 || f->pts != i) {
                fprintf(stderr, "%s seq %d no immediate output: %s\n", argv[2], i, av_err2str(status));
                return 9;
            }
            uint8_t *out = malloc(SIZE);
            if (cuda && (f->format != AV_PIX_FMT_CUDA || f->decode_error_flags ||
                         (f->flags & AV_FRAME_FLAG_CORRUPT) || av_hwframe_transfer_data(host, f, 0) < 0)) return 12;
            if (!out || !pack(cuda ? host : f, out)) return 10;
            av_frame_unref(host);
            av_frame_unref(f);
            int64_t elapsed = now_us() - start;
            if (memcmp(out, reference + i * SIZE, SIZE)) {
                fprintf(stderr, "%s seq %d I420 mismatch\n", argv[2], i);
                return 11;
            }
            free(out);
            printf("%s,%d,%d,%d,%" PRId64 ",%" PRId64 "\n", argv[2], run, i, key[i], open, elapsed);
        }
        av_frame_free(&host);
        av_frame_free(&f);
        avcodec_free_context(&ctx);
    }
    for (int i = 0; i < N; ++i) av_packet_free(&packets[i]);
    av_buffer_unref(&device);
    free(reference);
    return 0;
}
