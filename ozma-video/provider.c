// SPDX-License-Identifier: AGPL-3.0-only
// Private length-prefixed pipe provider. One context per worker process.
#include <libavcodec/avcodec.h>
#include <libavutil/opt.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <libavutil/intreadwrite.h>
#ifdef __linux__
#include <sys/prctl.h>
#endif

// Same synthetic YUV420 picture as the Rust control. Generate directly into
// encoder-owned storage; verification reads decoded planes without exporting.
static uint8_t fixture(AVFrame *f, unsigned tick, int write) {
    int peak=0;
    for(int c=0;c<3;c++) {
        int w=c?f->width/2:f->width,h=c?f->height/2:f->height;
        for(int y=0;y<h;y++) {
            uint8_t *row=f->data[c]+y*f->linesize[c];
            int pos=(tick*3)%w;
            for(int x=0;x<w;x++) {
                int expected=c?128:((pos<32 && y%128<64)?230:20+(x/4+y/4+tick)%176);
                if(write)row[x]=expected;
                else {int d=abs((int)row[x]-expected);if(d>peak)peak=d;}
                if(++pos==w)pos=0;
            }
        }
    }
    return peak;
}

static int output(const uint8_t *p, uint32_t n) {
    uint8_t h[4]={n>>24,n>>16,n>>8,n};
    return fwrite(h,1,4,stdout)==4 && fwrite(p,1,n,stdout)==n && !fflush(stdout);
}

int main(int argc,char **argv) {
#ifdef PR_SET_THP_DISABLE
    // Keep latency-sensitive worker allocations off synchronous huge-page compaction.
    prctl(PR_SET_THP_DISABLE,1,0,0,0);
#endif
    if(argc!=5) return 1;
    int source=!strcmp(argv[1],"source"),verify=!strcmp(argv[1],"verify"),relay=!strcmp(argv[1],"relay");
    int encode=source||relay||!strcmp(argv[1],"encode"), hevc=!strcmp(argv[2],"hevc");
    int w=atoi(argv[3]),h=atoi(argv[4]);
    if(w<64||w>1920||h<64||h>1080||w%2||h%2) return 1;
    av_log_set_level(AV_LOG_ERROR);
    const AVCodec *codec=encode?avcodec_find_encoder_by_name(hevc?"libx265":"libx264"):avcodec_find_decoder(hevc?AV_CODEC_ID_HEVC:AV_CODEC_ID_H264);
    if(!codec) return 2;
    AVCodecContext *ctx=avcodec_alloc_context3(codec);
    AVFrame *f=av_frame_alloc();AVPacket *p=av_packet_alloc();
    uint32_t size=w*h*3/2;
    uint8_t *raw=malloc(size);
    if(!ctx||!p||!f||!raw) return 3;
    AVCodecContext *input=NULL;
    if(relay){
        const AVCodec *avc=avcodec_find_decoder(AV_CODEC_ID_H264);
        if(!avc||!(input=avcodec_alloc_context3(avc)))return 3;
        input->thread_count=1;
        if(avcodec_open2(input,avc,NULL)<0)return 3;
    }
    ctx->thread_count=source&&w>=1280?4:1;
    if(encode){
        ctx->width=w;ctx->height=h;ctx->time_base=(AVRational){1,60};
        ctx->pix_fmt=AV_PIX_FMT_YUV420P;ctx->max_b_frames=0;ctx->gop_size=120;
        if(av_opt_set(ctx->priv_data,"forced-idr","1",0)<0 ||
           av_opt_set(ctx->priv_data,"preset","ultrafast",0)<0 ||
           av_opt_set(ctx->priv_data,"tune","zerolatency",0)<0 ||
           av_opt_set(ctx->priv_data,"crf",hevc?"22":"0",0)<0 ||
           av_opt_set(ctx->priv_data,hevc?"x265-params":"x264-params",
             hevc?(relay && w>=1280?"pools=4:wpp=1:frame-threads=1:log-level=error:repeat-headers=1:scenecut=0":"pools=none:frame-threads=1:log-level=error:repeat-headers=1:scenecut=0"):"repeat-headers=1:scenecut=0",0)<0) return 4;
        f->width=w;f->height=h;f->format=ctx->pix_fmt;
        if(!relay&&av_frame_get_buffer(f,32)<0)return 5;
    }
    if(avcodec_open2(ctx,codec,NULL)<0 || !output((const uint8_t*)"ok",2))return 6;
    int64_t pts=0;
    uint8_t head[5];
    while(fread(head,1,5,stdin)==5){
        uint32_t n=0;for(int j=1;j<=4;j++)n=(n<<8)|head[j];
        if(!n||n>8388608)return 7;
        uint8_t index[4];
        if(source||verify){if(n<4||fread(index,1,4,stdin)!=4)return 8;n-=4;}
        if(source){
            if(n||av_frame_make_writable(f)<0)return 8;
            fixture(f,AV_RB32(index),1);
        }else if(encode&&!relay){
            if(n!=size||fread(raw,1,n,stdin)!=n||av_frame_make_writable(f)<0)return 8;
        }else{
            if(av_new_packet(p,n)<0||fread(p->data,1,n,stdin)!=n)return 9;
            AVCodecContext *dec=relay?input:ctx;
            if(head[0])avcodec_flush_buffers(dec);
            if(avcodec_send_packet(dec,p)<0||avcodec_receive_frame(dec,f)<0)return 10;
            if(f->width!=w||f->height!=h||f->format!=AV_PIX_FMT_YUV420P||f->decode_error_flags)return 11;
            if(verify){
                uint8_t peak=fixture(f,AV_RB32(index),0);
                if(!output(&peak,1))return 15;
                av_frame_unref(f);av_packet_unref(p);continue;
            }
            if(relay)av_packet_unref(p);
        }
        uint8_t *q=raw;
        for(int c=0;!source&&!relay&&c<3;c++){
            int cols=c?w/2:w,rows=c?h/2:h;
            for(int y=0;y<rows;y++){
                uint8_t *row=f->data[c]+y*f->linesize[c];
                if(encode)memcpy(row,q,cols);else memcpy(q,row,cols);
                q+=cols;
            }
        }
        if(encode){
            f->pts=pts++;f->pict_type=head[0]?AV_PICTURE_TYPE_I:AV_PICTURE_TYPE_NONE;
            if(avcodec_send_frame(ctx,f)<0||avcodec_receive_packet(ctx,p)<0)return 12;
            if(head[0]&&!(p->flags&AV_PKT_FLAG_KEY))return 13;
            if(!output(p->data,p->size))return 14;
            if(relay)av_frame_unref(f);
        }else{if(!output(raw,size))return 15;av_frame_unref(f);}
        av_packet_unref(p);
    }
    free(raw);av_packet_free(&p);av_frame_free(&f);avcodec_free_context(&ctx);avcodec_free_context(&input);return 0;
}
