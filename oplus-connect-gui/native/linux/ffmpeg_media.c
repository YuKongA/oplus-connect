#define _POSIX_C_SOURCE 200809L

#include <errno.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavutil/error.h>
#include <libavutil/frame.h>
#include <libavutil/hwcontext.h>
#include <libavutil/imgutils.h>
#include <libavutil/log.h>
#include <libavutil/opt.h>
#include <libavutil/pixfmt.h>
#include <libswscale/swscale.h>

/* Shared pixel format codes matching Rust `LinuxPixelFormat`. */
enum {
    OPLUS_PIX_BGRX = 0,
    OPLUS_PIX_BGRA = 1,
    OPLUS_PIX_RGBX = 2,
    OPLUS_PIX_RGBA = 3,
    OPLUS_PIX_NV12 = 4,
    OPLUS_PIX_I420 = 5,
};

static void set_err(char *err, size_t err_len, const char *msg) {
    if (!err || err_len == 0) return;
    snprintf(err, err_len, "%s", msg ? msg : "unknown error");
}

static void set_av_err(char *err, size_t err_len, const char *ctx, int code) {
    if (!err || err_len == 0) return;
    char avbuf[128];
    av_strerror(code, avbuf, sizeof(avbuf));
    snprintf(err, err_len, "%s: %s", ctx, avbuf);
}

static enum AVPixelFormat oplus_to_av_pixfmt(int fmt) {
    switch (fmt) {
        case OPLUS_PIX_BGRX: return AV_PIX_FMT_BGR0;
        case OPLUS_PIX_BGRA: return AV_PIX_FMT_BGRA;
        case OPLUS_PIX_RGBX: return AV_PIX_FMT_RGB0;
        case OPLUS_PIX_RGBA: return AV_PIX_FMT_RGBA;
        case OPLUS_PIX_NV12: return AV_PIX_FMT_NV12;
        case OPLUS_PIX_I420: return AV_PIX_FMT_YUV420P;
        default: return AV_PIX_FMT_NONE;
    }
}

static int open_vaapi_device(AVBufferRef **out_ctx) {
    *out_ctx = NULL;
    const char *override_dev = getenv("OPLUS_VAAPI_DEVICE");
    if (override_dev && override_dev[0] != '\0') {
        return av_hwdevice_ctx_create(out_ctx, AV_HWDEVICE_TYPE_VAAPI, override_dev, NULL, 0);
    }
    int rc = av_hwdevice_ctx_create(out_ctx, AV_HWDEVICE_TYPE_VAAPI, NULL, NULL, 0);
    if (rc == 0) return 0;

    char path[32];
    for (int i = 128; i <= 135; i++) {
        snprintf(path, sizeof(path), "/dev/dri/renderD%d", i);
        rc = av_hwdevice_ctx_create(out_ctx, AV_HWDEVICE_TYPE_VAAPI, path, NULL, 0);
        if (rc == 0) return 0;
    }
    return rc;
}

static enum AVPixelFormat normalize_sws_src_fmt(enum AVPixelFormat fmt, int *out_full_range) {
    *out_full_range = 0;
    switch (fmt) {
        case AV_PIX_FMT_YUVJ420P: *out_full_range = 1; return AV_PIX_FMT_YUV420P;
        case AV_PIX_FMT_YUVJ422P: *out_full_range = 1; return AV_PIX_FMT_YUV422P;
        case AV_PIX_FMT_YUVJ444P: *out_full_range = 1; return AV_PIX_FMT_YUV444P;
        case AV_PIX_FMT_YUVJ440P: *out_full_range = 1; return AV_PIX_FMT_YUV440P;
        default: return fmt;
    }
}

/* Matches `cast_media::display_size` (MAX_SIDE = 1560.0). */
static void compute_display_size(uint32_t width, uint32_t height, int sar_num, int sar_den,
                                 uint32_t *out_w, uint32_t *out_h) {
    const double max_side = 1560.0;
    double ratio = (sar_num > 0 && sar_den > 0) ? ((double)sar_num / (double)sar_den) : 1.0;
    double w = (double)(width < 2 ? 2 : width) * ratio;
    double h = (double)(height < 2 ? 2 : height);
    double long_side = w > h ? w : h;
    double scale = max_side / long_side;
    if (scale > 1.0) scale = 1.0;
    uint32_t dw = ((uint32_t)(w * scale)) & ~1u;
    uint32_t dh = ((uint32_t)(h * scale)) & ~1u;
    *out_w = dw < 2 ? 2 : dw;
    *out_h = dh < 2 ? 2 : dh;
}

/* =========================== VIDEO DECODER =========================== */

typedef struct OplusVideoDecoder {
    AVCodecContext *ctx;
    AVBufferRef *hw_device_ctx;
    AVPacket *pkt;
    AVFrame *frame;
    AVFrame *tmp_frame;
    AVFrame *sw_frame;
    struct SwsContext *sws;
    int sws_src_w;
    int sws_src_h;
    int sws_src_fmt;
    int sws_dst_w;
    int sws_dst_h;
    int use_vaapi;
    uint8_t *pkt_buf;
    size_t pkt_cap;
    uint8_t *bgra_buf;
    size_t bgra_cap;
} OplusVideoDecoder;

static enum AVPixelFormat get_vaapi_hw_format(AVCodecContext *ctx, const enum AVPixelFormat *pix_fmts) {
    (void)ctx;
    for (const enum AVPixelFormat *p = pix_fmts; *p != AV_PIX_FMT_NONE; p++) {
        if (*p == AV_PIX_FMT_VAAPI) {
            return *p;
        }
    }
    /* Fall back to first offered software format if VA-API isn't available for this stream. */
    return pix_fmts[0];
}

int oplus_vdec_probe(int is_h265, int *out_hw, char *err, size_t err_len) {
    av_log_set_level(AV_LOG_ERROR);
    enum AVCodecID id = is_h265 ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264;
    if (!avcodec_find_decoder(id)) {
        set_err(err, err_len, is_h265 ? "FFmpeg HEVC decoder not found" : "FFmpeg H.264 decoder not found");
        return -1;
    }
    AVBufferRef *hw = NULL;
    int hw_ok = (open_vaapi_device(&hw) == 0);
    if (hw) av_buffer_unref(&hw);
    if (out_hw) *out_hw = hw_ok ? 1 : 0;
    return 0;
}

static int open_decoder_context(OplusVideoDecoder *dec, const AVCodec *codec, int try_hw,
                                char *err, size_t err_len) {
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx) {
        set_err(err, err_len, "avcodec_alloc_context3 failed");
        return -1;
    }
    ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    ctx->flags2 |= AV_CODEC_FLAG2_FAST;

    AVBufferRef *hw_dev = NULL;
    if (try_hw && open_vaapi_device(&hw_dev) == 0) {
        ctx->hw_device_ctx = av_buffer_ref(hw_dev);
        ctx->get_format = get_vaapi_hw_format;
        dec->use_vaapi = 1;
    } else {
        /* Single-slice threading keeps decode latency at zero buffered frames. */
        ctx->thread_count = 1;
        ctx->thread_type = FF_THREAD_SLICE;
        dec->use_vaapi = 0;
    }

    int rc = avcodec_open2(ctx, codec, NULL);
    if (rc < 0) {
        avcodec_free_context(&ctx);
        if (hw_dev) av_buffer_unref(&hw_dev);
        dec->use_vaapi = 0;
        set_av_err(err, err_len, "avcodec_open2", rc);
        return -1;
    }

    dec->ctx = ctx;
    dec->hw_device_ctx = hw_dev;
    return 0;
}

OplusVideoDecoder *oplus_vdec_create(int is_h265, int prefer_hw, int *out_hw, char *err, size_t err_len) {
    av_log_set_level(AV_LOG_ERROR);
    enum AVCodecID id = is_h265 ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264;
    const AVCodec *codec = avcodec_find_decoder(id);
    if (!codec) {
        set_err(err, err_len, is_h265 ? "FFmpeg HEVC decoder not found" : "FFmpeg H.264 decoder not found");
        return NULL;
    }

    OplusVideoDecoder *dec = calloc(1, sizeof(*dec));
    if (!dec) {
        set_err(err, err_len, "out of memory allocating decoder");
        return NULL;
    }
    dec->sws_src_fmt = AV_PIX_FMT_NONE;

    if (prefer_hw) {
        if (open_decoder_context(dec, codec, 1, err, err_len) != 0) {
            if (open_decoder_context(dec, codec, 0, err, err_len) != 0) {
                free(dec);
                return NULL;
            }
        }
    } else {
        if (open_decoder_context(dec, codec, 0, err, err_len) != 0) {
            free(dec);
            return NULL;
        }
    }

    dec->pkt = av_packet_alloc();
    dec->frame = av_frame_alloc();
    dec->tmp_frame = av_frame_alloc();
    dec->sw_frame = av_frame_alloc();
    if (!dec->pkt || !dec->frame || !dec->tmp_frame || !dec->sw_frame) {
        set_err(err, err_len, "out of memory allocating FFmpeg packet/frames");
        if (dec->pkt) av_packet_free(&dec->pkt);
        if (dec->frame) av_frame_free(&dec->frame);
        if (dec->tmp_frame) av_frame_free(&dec->tmp_frame);
        if (dec->sw_frame) av_frame_free(&dec->sw_frame);
        if (dec->ctx) avcodec_free_context(&dec->ctx);
        if (dec->hw_device_ctx) av_buffer_unref(&dec->hw_device_ctx);
        free(dec);
        return NULL;
    }

    if (out_hw) *out_hw = dec->use_vaapi;
    return dec;
}

int oplus_vdec_decode(OplusVideoDecoder *dec, const uint8_t *data, size_t len, int64_t pts,
                      uint32_t *out_w, uint32_t *out_h, const uint8_t **out_bgra, size_t *out_bgra_len,
                      int *out_needs_keyframe, char *err, size_t err_len) {
    if (!dec || !data || len == 0) return 0;
    if (out_needs_keyframe) *out_needs_keyframe = 0;

    size_t needed = len + AV_INPUT_BUFFER_PADDING_SIZE;
    if (needed > dec->pkt_cap) {
        uint8_t *grown = realloc(dec->pkt_buf, needed);
        if (!grown) {
            set_err(err, err_len, "out of memory growing packet buffer");
            return -1;
        }
        dec->pkt_buf = grown;
        dec->pkt_cap = needed;
    }
    memcpy(dec->pkt_buf, data, len);
    memset(dec->pkt_buf + len, 0, AV_INPUT_BUFFER_PADDING_SIZE);

    av_packet_unref(dec->pkt);
    dec->pkt->data = dec->pkt_buf;
    dec->pkt->size = (int)len;
    dec->pkt->pts = pts;
    dec->pkt->dts = pts;

    int send_rc = avcodec_send_packet(dec->ctx, dec->pkt);
    if (send_rc < 0 && send_rc != AVERROR(EAGAIN)) {
        if (out_needs_keyframe) *out_needs_keyframe = 1;
        set_av_err(err, err_len, "avcodec_send_packet", send_rc);
        return -1;
    }

    int got_frame = 0;
    for (int attempt = 0; attempt < 2; attempt++) {
        for (;;) {
            int rc = avcodec_receive_frame(dec->ctx, dec->tmp_frame);
            if (rc == AVERROR(EAGAIN) || rc == AVERROR_EOF) {
                break;
            }
            if (rc < 0) {
                if (out_needs_keyframe) *out_needs_keyframe = 1;
                set_av_err(err, err_len, "avcodec_receive_frame", rc);
                return -1;
            }
            av_frame_unref(dec->frame);
            av_frame_move_ref(dec->frame, dec->tmp_frame);
            got_frame = 1;
        }
        if (send_rc == AVERROR(EAGAIN)) {
            send_rc = avcodec_send_packet(dec->ctx, dec->pkt);
            if (send_rc < 0) {
                if (out_needs_keyframe) *out_needs_keyframe = 1;
                set_av_err(err, err_len, "avcodec_send_packet(retry)", send_rc);
                return -1;
            }
        } else {
            break;
        }
    }

    if (!got_frame) {
        return 0;
    }

    AVFrame *src = dec->frame;
    if (src->format == AV_PIX_FMT_VAAPI) {
        av_frame_unref(dec->sw_frame);
        int rc = av_hwframe_transfer_data(dec->sw_frame, src, 0);
        if (rc < 0) {
            set_av_err(err, err_len, "av_hwframe_transfer_data", rc);
            return -1;
        }
        dec->sw_frame->sample_aspect_ratio = src->sample_aspect_ratio;
        dec->sw_frame->color_range = src->color_range;
        src = dec->sw_frame;
    }

    if (src->width <= 0 || src->height <= 0) {
        return 0;
    }

    uint32_t dst_w = 0, dst_h = 0;
    compute_display_size((uint32_t)src->width, (uint32_t)src->height,
                         src->sample_aspect_ratio.num, src->sample_aspect_ratio.den,
                         &dst_w, &dst_h);

    int full_range = (src->color_range == AVCOL_RANGE_JPEG);
    int yuvj_full = 0;
    enum AVPixelFormat sws_fmt = normalize_sws_src_fmt((enum AVPixelFormat)src->format, &yuvj_full);
    full_range |= yuvj_full;

    if (!dec->sws || dec->sws_src_w != src->width || dec->sws_src_h != src->height ||
        dec->sws_src_fmt != (int)sws_fmt || dec->sws_dst_w != (int)dst_w ||
        dec->sws_dst_h != (int)dst_h) {
        dec->sws = sws_getCachedContext(dec->sws,
                                        src->width, src->height, sws_fmt,
                                        (int)dst_w, (int)dst_h, AV_PIX_FMT_BGRA,
                                        SWS_BILINEAR, NULL, NULL, NULL);
        if (!dec->sws) {
            set_err(err, err_len, "sws_getCachedContext failed for decoder");
            return -1;
        }
        if (full_range) {
            const int *coeffs = sws_getCoefficients(SWS_CS_ITU709);
            sws_setColorspaceDetails(dec->sws, coeffs, 1, coeffs, 1, 0, 1 << 16, 1 << 16);
        }
        dec->sws_src_w = src->width;
        dec->sws_src_h = src->height;
        dec->sws_src_fmt = (int)sws_fmt;
        dec->sws_dst_w = (int)dst_w;
        dec->sws_dst_h = (int)dst_h;
    }

    size_t bgra_len = (size_t)dst_w * (size_t)dst_h * 4u;
    if (bgra_len > dec->bgra_cap) {
        uint8_t *grown = realloc(dec->bgra_buf, bgra_len);
        if (!grown) {
            set_err(err, err_len, "out of memory growing BGRA buffer");
            return -1;
        }
        dec->bgra_buf = grown;
        dec->bgra_cap = bgra_len;
    }

    uint8_t *dst_data[4] = { dec->bgra_buf, NULL, NULL, NULL };
    int dst_linesize[4] = { (int)(dst_w * 4u), 0, 0, 0 };

    sws_scale(dec->sws,
              (const uint8_t *const *)src->data, src->linesize,
              0, src->height,
              dst_data, dst_linesize);

    *out_w = dst_w;
    *out_h = dst_h;
    *out_bgra = dec->bgra_buf;
    *out_bgra_len = bgra_len;
    return 1;
}

void oplus_vdec_destroy(OplusVideoDecoder *dec) {
    if (!dec) return;
    if (dec->sws) sws_freeContext(dec->sws);
    if (dec->pkt) av_packet_free(&dec->pkt);
    if (dec->frame) av_frame_free(&dec->frame);
    if (dec->tmp_frame) av_frame_free(&dec->tmp_frame);
    if (dec->sw_frame) av_frame_free(&dec->sw_frame);
    if (dec->ctx) avcodec_free_context(&dec->ctx);
    if (dec->hw_device_ctx) av_buffer_unref(&dec->hw_device_ctx);
    free(dec->pkt_buf);
    free(dec->bgra_buf);
    free(dec);
}

/* =========================== VIDEO ENCODER =========================== */

typedef struct OplusVideoEncoder {
    AVCodecContext *ctx;
    AVBufferRef *hw_device_ctx;
    AVBufferRef *hw_frames_ctx;
    AVFrame *sw_frame;
    AVFrame *hw_frame;
    AVPacket *pkt;
    struct SwsContext *sws;
    int sws_src_w;
    int sws_src_h;
    int sws_src_fmt;
    int out_w;
    int out_h;
    int render_w;
    int render_h;
    int pad_x;
    int pad_y;
    int fps;
    int use_vaapi;
    int is_x264;
    int force_next_keyframe;
    const char *vaapi_profile;
    const char *vaapi_coder;
    enum AVPixelFormat sw_fmt;
    uint8_t *out_buf;
    size_t out_cap;
} OplusVideoEncoder;

void oplus_venc_destroy(OplusVideoEncoder *enc);

static void fill_black_yuv(AVFrame *frame) {
    if (!frame || !frame->data[0]) return;
    if (frame->format == AV_PIX_FMT_NV12) {
        for (int y = 0; y < frame->height; y++) {
            memset(frame->data[0] + (size_t)y * (size_t)frame->linesize[0], 16, (size_t)frame->width);
        }
        for (int y = 0; y < frame->height / 2; y++) {
            memset(frame->data[1] + (size_t)y * (size_t)frame->linesize[1], 128, (size_t)frame->width);
        }
    } else if (frame->format == AV_PIX_FMT_YUV420P) {
        for (int y = 0; y < frame->height; y++) {
            memset(frame->data[0] + (size_t)y * (size_t)frame->linesize[0], 16, (size_t)frame->width);
        }
        for (int y = 0; y < frame->height / 2; y++) {
            memset(frame->data[1] + (size_t)y * (size_t)frame->linesize[1], 128, (size_t)(frame->width / 2));
            memset(frame->data[2] + (size_t)y * (size_t)frame->linesize[2], 128, (size_t)(frame->width / 2));
        }
    }
}

static AVCodecContext *open_vaapi_codec_ctx(const OplusVideoEncoder *enc,
                                            AVBufferRef *hw_frames,
                                            uint32_t bitrate_kbps,
                                            const char *profile_name,
                                            const char *coder_name,
                                            char *err, size_t err_len) {
    const AVCodec *codec = avcodec_find_encoder_by_name("h264_vaapi");
    if (!codec) {
        set_err(err, err_len, "h264_vaapi encoder not available");
        return NULL;
    }

    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx) {
        set_err(err, err_len, "avcodec_alloc_context3 failed");
        return NULL;
    }

    ctx->width = enc->out_w;
    ctx->height = enc->out_h;
    ctx->time_base = (AVRational){ 1, 90000 };
    ctx->framerate = (AVRational){ enc->fps, 1 };
    ctx->pix_fmt = AV_PIX_FMT_VAAPI;
    ctx->hw_frames_ctx = av_buffer_ref(hw_frames);
    ctx->gop_size = enc->fps;
    ctx->max_b_frames = 0;
    ctx->refs = 1;
    ctx->bit_rate = (int64_t)bitrate_kbps * 1000;
    ctx->rc_max_rate = (int64_t)bitrate_kbps * 1000;
    ctx->rc_buffer_size = (int)(bitrate_kbps * 1000);
    ctx->color_range = AVCOL_RANGE_MPEG;

    av_opt_set(ctx->priv_data, "async_depth", "1", 0);
    av_opt_set(ctx->priv_data, "idr_interval", "0", 0);
    av_opt_set(ctx->priv_data, "aud", "0", 0);
    av_opt_set(ctx->priv_data, "rc_mode", "VBR", 0);
    if (profile_name) {
        av_opt_set(ctx->priv_data, "profile", profile_name, 0);
    }
    if (coder_name) {
        av_opt_set(ctx->priv_data, "coder", coder_name, 0);
    }

    int rc = avcodec_open2(ctx, codec, NULL);
    if (rc < 0) {
        avcodec_free_context(&ctx);
        set_av_err(err, err_len, "avcodec_open2(h264_vaapi)", rc);
        return NULL;
    }
    return ctx;
}

static int try_open_vaapi_encoder(OplusVideoEncoder *enc, uint32_t bitrate_kbps,
                                  const char *profile_name, const char *coder_name,
                                  char *err, size_t err_len) {
    AVBufferRef *hw_dev = NULL;
    int rc = open_vaapi_device(&hw_dev);
    if (rc < 0) {
        set_av_err(err, err_len, "open VA-API device", rc);
        return -1;
    }

    AVBufferRef *hw_frames = av_hwframe_ctx_alloc(hw_dev);
    if (!hw_frames) {
        av_buffer_unref(&hw_dev);
        set_err(err, err_len, "av_hwframe_ctx_alloc failed");
        return -1;
    }

    AVHWFramesContext *frames_ctx = (AVHWFramesContext *)hw_frames->data;
    frames_ctx->format = AV_PIX_FMT_VAAPI;
    frames_ctx->sw_format = AV_PIX_FMT_NV12;
    frames_ctx->width = enc->out_w;
    frames_ctx->height = enc->out_h;
    frames_ctx->initial_pool_size = 8;

    rc = av_hwframe_ctx_init(hw_frames);
    if (rc < 0) {
        av_buffer_unref(&hw_frames);
        av_buffer_unref(&hw_dev);
        set_av_err(err, err_len, "av_hwframe_ctx_init", rc);
        return -1;
    }

    AVCodecContext *ctx = open_vaapi_codec_ctx(enc, hw_frames, bitrate_kbps, profile_name, coder_name, err, err_len);
    if (!ctx) {
        av_buffer_unref(&hw_frames);
        av_buffer_unref(&hw_dev);
        return -1;
    }

    enc->ctx = ctx;
    enc->hw_device_ctx = hw_dev;
    enc->hw_frames_ctx = hw_frames;
    enc->use_vaapi = 1;
    enc->is_x264 = 0;
    enc->vaapi_profile = profile_name;
    enc->vaapi_coder = coder_name;
    enc->sw_fmt = AV_PIX_FMT_NV12;
    return 0;
}

static int try_open_sw_encoder(OplusVideoEncoder *enc, uint32_t bitrate_kbps, char *err, size_t err_len) {
    const AVCodec *codec = avcodec_find_encoder_by_name("libx264");
    int is_x264 = (codec != NULL);
    if (!codec) {
        codec = avcodec_find_encoder_by_name("libopenh264");
    }
    if (!codec) {
        codec = avcodec_find_encoder(AV_CODEC_ID_H264);
    }
    if (!codec) {
        set_err(err, err_len, "no H.264 software encoder (libx264/libopenh264) available");
        return -1;
    }

    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx) {
        set_err(err, err_len, "avcodec_alloc_context3 failed");
        return -1;
    }

    ctx->width = enc->out_w;
    ctx->height = enc->out_h;
    ctx->time_base = (AVRational){ 1, 90000 };
    ctx->framerate = (AVRational){ enc->fps, 1 };
    ctx->pix_fmt = AV_PIX_FMT_YUV420P;
    ctx->gop_size = enc->fps;
    ctx->max_b_frames = 0;
    ctx->refs = 1;
    ctx->bit_rate = (int64_t)bitrate_kbps * 1000;
    ctx->rc_max_rate = (int64_t)bitrate_kbps * 1000;
    ctx->rc_buffer_size = (int)(bitrate_kbps * 1000);
    ctx->color_range = AVCOL_RANGE_MPEG;

    if (is_x264) {
        av_opt_set(ctx->priv_data, "preset", "ultrafast", 0);
        av_opt_set(ctx->priv_data, "tune", "zerolatency", 0);
        av_opt_set(ctx->priv_data, "profile", "baseline", 0);
        av_opt_set(ctx->priv_data, "x264-params", "repeat-headers=1:bframes=0:scenecut=0", 0);
    }

    int rc = avcodec_open2(ctx, codec, NULL);
    if (rc < 0) {
        avcodec_free_context(&ctx);
        set_av_err(err, err_len, "avcodec_open2(sw h264)", rc);
        return -1;
    }

    enc->ctx = ctx;
    enc->use_vaapi = 0;
    enc->is_x264 = is_x264;
    enc->sw_fmt = AV_PIX_FMT_YUV420P;
    return 0;
}

OplusVideoEncoder *oplus_venc_create(uint32_t out_w, uint32_t out_h,
                                     uint32_t render_w, uint32_t render_h,
                                     uint32_t pad_x, uint32_t pad_y,
                                     uint32_t fps, uint32_t bitrate_kbps,
                                     int prefer_hw, int *out_hw,
                                     char *err, size_t err_len) {
    av_log_set_level(AV_LOG_ERROR);

    out_w = (out_w & ~1u);
    out_h = (out_h & ~1u);
    render_w = (render_w & ~1u);
    render_h = (render_h & ~1u);
    pad_x = (pad_x & ~1u);
    pad_y = (pad_y & ~1u);

    if (out_w < 2 || out_h < 2 || render_w < 2 || render_h < 2 ||
        pad_x + render_w > out_w || pad_y + render_h > out_h) {
        set_err(err, err_len, "invalid encoder geometry");
        return NULL;
    }

    OplusVideoEncoder *enc = calloc(1, sizeof(*enc));
    if (!enc) {
        set_err(err, err_len, "out of memory allocating encoder");
        return NULL;
    }
    enc->sws_src_fmt = AV_PIX_FMT_NONE;
    enc->out_w = (int)out_w;
    enc->out_h = (int)out_h;
    enc->render_w = (int)render_w;
    enc->render_h = (int)render_h;
    enc->pad_x = (int)pad_x;
    enc->pad_y = (int)pad_y;
    enc->fps = (int)(fps == 0 ? 60 : fps);

    int opened = 0;
    if (prefer_hw) {
        if (try_open_vaapi_encoder(enc, bitrate_kbps, "constrained_baseline", "cavlc", err, err_len) == 0 ||
            try_open_vaapi_encoder(enc, bitrate_kbps, "main", "cabac", err, err_len) == 0 ||
            try_open_vaapi_encoder(enc, bitrate_kbps, NULL, NULL, err, err_len) == 0) {
            opened = 1;
        }
    }
    if (!opened) {
        if (try_open_sw_encoder(enc, bitrate_kbps, err, err_len) != 0) {
            free(enc);
            return NULL;
        }
    }

    enc->sw_frame = av_frame_alloc();
    enc->pkt = av_packet_alloc();
    if (enc->use_vaapi) {
        enc->hw_frame = av_frame_alloc();
    }
    if (!enc->sw_frame || !enc->pkt || (enc->use_vaapi && !enc->hw_frame)) {
        set_err(err, err_len, "out of memory allocating encoder buffers");
        oplus_venc_destroy(enc);
        return NULL;
    }

    enc->sw_frame->format = enc->sw_fmt;
    enc->sw_frame->width = enc->out_w;
    enc->sw_frame->height = enc->out_h;
    enc->sw_frame->color_range = AVCOL_RANGE_MPEG;
    int rc = av_frame_get_buffer(enc->sw_frame, 32);
    if (rc < 0) {
        set_av_err(err, err_len, "av_frame_get_buffer", rc);
        oplus_venc_destroy(enc);
        return NULL;
    }
    fill_black_yuv(enc->sw_frame);

    if (out_hw) *out_hw = enc->use_vaapi;
    return enc;
}

int oplus_venc_set_bitrate(OplusVideoEncoder *enc, uint32_t bitrate_kbps) {
    if (!enc || !enc->ctx || bitrate_kbps == 0) return -1;

    if (enc->use_vaapi) {
        /* FFmpeg's h264_vaapi reads bit_rate once in avcodec_open2(); reopen context on
         * the existing hw_frames_ctx so the new bitrate takes effect immediately. */
        char errbuf[128];
        AVCodecContext *next = open_vaapi_codec_ctx(
            enc, enc->hw_frames_ctx, bitrate_kbps, enc->vaapi_profile, enc->vaapi_coder,
            errbuf, sizeof(errbuf));
        if (!next) {
            return -1;
        }
        avcodec_free_context(&enc->ctx);
        enc->ctx = next;
        enc->force_next_keyframe = 1;
        return 0;
    }

    if (enc->is_x264) {
        int64_t bps = (int64_t)bitrate_kbps * 1000;
        enc->ctx->bit_rate = bps;
        enc->ctx->rc_max_rate = bps;
        enc->ctx->rc_buffer_size = (int)bps;
        return 0;
    }

    /* Non-x264 software encoders (e.g. libopenh264): reopen with updated bitrate. */
    AVCodecContext *prev = enc->ctx;
    char errbuf[128];
    if (try_open_sw_encoder(enc, bitrate_kbps, errbuf, sizeof(errbuf)) != 0) {
        enc->ctx = prev;
        return -1;
    }
    avcodec_free_context(&prev);
    enc->force_next_keyframe = 1;
    return 0;
}

int oplus_venc_encode(OplusVideoEncoder *enc,
                      int src_fmt_code, uint32_t src_w, uint32_t src_h,
                      const uint8_t *plane0, uint32_t stride0,
                      const uint8_t *plane1, uint32_t stride1,
                      const uint8_t *plane2, uint32_t stride2,
                      int64_t pts_90k, int force_keyframe,
                      const uint8_t **out_data, size_t *out_len, int *out_is_keyframe,
                      char *err, size_t err_len) {
    if (!enc || !plane0 || src_w == 0 || src_h == 0) return -1;

    enum AVPixelFormat src_fmt = oplus_to_av_pixfmt(src_fmt_code);
    if (src_fmt == AV_PIX_FMT_NONE) {
        set_err(err, err_len, "unsupported source pixel format");
        return -1;
    }
    if (src_fmt == AV_PIX_FMT_BGR0 || src_fmt == AV_PIX_FMT_BGRA ||
        src_fmt == AV_PIX_FMT_RGB0 || src_fmt == AV_PIX_FMT_RGBA) {
        if ((uint64_t)stride0 < (uint64_t)src_w * 4u) {
            set_err(err, err_len, "undersized packed RGB stride");
            return -1;
        }
    } else if (src_fmt == AV_PIX_FMT_NV12) {
        if (!plane1 || src_w < 2 || src_h < 2 || stride0 < src_w || stride1 < src_w) {
            set_err(err, err_len, "invalid NV12 plane pointers or strides");
            return -1;
        }
    } else if (src_fmt == AV_PIX_FMT_YUV420P) {
        uint32_t chroma_w = (src_w + 1u) / 2u;
        if (!plane1 || !plane2 || src_w < 2 || src_h < 2 ||
            stride0 < src_w || stride1 < chroma_w || stride2 < chroma_w) {
            set_err(err, err_len, "invalid I420 plane pointers or strides");
            return -1;
        }
    }

    int rc = av_frame_make_writable(enc->sw_frame);
    if (rc < 0) {
        set_av_err(err, err_len, "av_frame_make_writable", rc);
        return -1;
    }
    if (enc->pad_x > 0 || enc->pad_y > 0) {
        /* If make_writable allocated a fresh buffer, ensure letterbox borders stay black. */
        fill_black_yuv(enc->sw_frame);
    }

    if (!enc->sws || enc->sws_src_w != (int)src_w || enc->sws_src_h != (int)src_h ||
        enc->sws_src_fmt != (int)src_fmt) {
        enc->sws = sws_getCachedContext(enc->sws,
                                        (int)src_w, (int)src_h, src_fmt,
                                        enc->render_w, enc->render_h, enc->sw_fmt,
                                        SWS_FAST_BILINEAR, NULL, NULL, NULL);
        if (!enc->sws) {
            set_err(err, err_len, "sws_getCachedContext failed for encoder");
            return -1;
        }
        enc->sws_src_w = (int)src_w;
        enc->sws_src_h = (int)src_h;
        enc->sws_src_fmt = (int)src_fmt;
    }

    const uint8_t *src_data[4] = { plane0, plane1, plane2, NULL };
    int src_linesize[4] = { (int)stride0, (int)stride1, (int)stride2, 0 };

    uint8_t *dst_data[4] = { NULL, NULL, NULL, NULL };
    int dst_linesize[4] = { enc->sw_frame->linesize[0], enc->sw_frame->linesize[1],
                            enc->sw_frame->linesize[2], 0 };
    if (enc->sw_fmt == AV_PIX_FMT_NV12) {
        dst_data[0] = enc->sw_frame->data[0] + (size_t)enc->pad_y * (size_t)dst_linesize[0] + (size_t)enc->pad_x;
        dst_data[1] = enc->sw_frame->data[1] + (size_t)(enc->pad_y / 2) * (size_t)dst_linesize[1] + (size_t)enc->pad_x;
    } else {
        dst_data[0] = enc->sw_frame->data[0] + (size_t)enc->pad_y * (size_t)dst_linesize[0] + (size_t)enc->pad_x;
        dst_data[1] = enc->sw_frame->data[1] + (size_t)(enc->pad_y / 2) * (size_t)dst_linesize[1] + (size_t)(enc->pad_x / 2);
        dst_data[2] = enc->sw_frame->data[2] + (size_t)(enc->pad_y / 2) * (size_t)dst_linesize[2] + (size_t)(enc->pad_x / 2);
    }

    sws_scale(enc->sws, src_data, src_linesize, 0, (int)src_h, dst_data, dst_linesize);

    AVFrame *send_frame = enc->sw_frame;
    if (enc->use_vaapi) {
        av_frame_unref(enc->hw_frame);
        rc = av_hwframe_get_buffer(enc->hw_frames_ctx, enc->hw_frame, 0);
        if (rc < 0) {
            set_av_err(err, err_len, "av_hwframe_get_buffer", rc);
            return -1;
        }
        rc = av_hwframe_transfer_data(enc->hw_frame, enc->sw_frame, 0);
        if (rc < 0) {
            set_av_err(err, err_len, "av_hwframe_transfer_data(upload)", rc);
            return -1;
        }
        send_frame = enc->hw_frame;
    }

    send_frame->pts = pts_90k;
    if (force_keyframe || enc->force_next_keyframe) {
        send_frame->pict_type = AV_PICTURE_TYPE_I;
        send_frame->flags |= AV_FRAME_FLAG_KEY;
        enc->force_next_keyframe = 0;
    } else {
        send_frame->pict_type = AV_PICTURE_TYPE_NONE;
        send_frame->flags &= ~AV_FRAME_FLAG_KEY;
    }

    rc = avcodec_send_frame(enc->ctx, send_frame);
    if (rc < 0) {
        set_av_err(err, err_len, "avcodec_send_frame", rc);
        return -1;
    }

    av_packet_unref(enc->pkt);
    rc = avcodec_receive_packet(enc->ctx, enc->pkt);
    if (rc == AVERROR(EAGAIN) || rc == AVERROR_EOF) {
        return 0;
    }
    if (rc < 0) {
        set_av_err(err, err_len, "avcodec_receive_packet", rc);
        return -1;
    }

    size_t pkt_len = (size_t)enc->pkt->size;
    if (pkt_len == 0) {
        return 0;
    }
    if (pkt_len > enc->out_cap) {
        uint8_t *grown = realloc(enc->out_buf, pkt_len);
        if (!grown) {
            set_err(err, err_len, "out of memory growing encoded packet buffer");
            return -1;
        }
        enc->out_buf = grown;
        enc->out_cap = pkt_len;
    }
    memcpy(enc->out_buf, enc->pkt->data, pkt_len);

    *out_data = enc->out_buf;
    *out_len = pkt_len;
    if (out_is_keyframe) {
        *out_is_keyframe = (enc->pkt->flags & AV_PKT_FLAG_KEY) ? 1 : 0;
    }
    return 1;
}

void oplus_venc_destroy(OplusVideoEncoder *enc) {
    if (!enc) return;
    if (enc->sws) sws_freeContext(enc->sws);
    if (enc->pkt) av_packet_free(&enc->pkt);
    if (enc->hw_frame) av_frame_free(&enc->hw_frame);
    if (enc->sw_frame) av_frame_free(&enc->sw_frame);
    if (enc->ctx) avcodec_free_context(&enc->ctx);
    if (enc->hw_frames_ctx) av_buffer_unref(&enc->hw_frames_ctx);
    if (enc->hw_device_ctx) av_buffer_unref(&enc->hw_device_ctx);
    free(enc->out_buf);
    free(enc);
}
