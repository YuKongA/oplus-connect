#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

#include <opus.h>
#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>
#include <spa/param/video/format-utils.h>
#include <spa/pod/builder.h>

/* Shared pixel format codes matching ffmpeg_media.c & Rust. */
enum {
    OPLUS_PIX_BGRX = 0,
    OPLUS_PIX_BGRA = 1,
    OPLUS_PIX_RGBX = 2,
    OPLUS_PIX_RGBA = 3,
    OPLUS_PIX_NV12 = 4,
    OPLUS_PIX_I420 = 5,
};

static pthread_once_t g_pw_once = PTHREAD_ONCE_INIT;

static void pw_init_once_cb(void) {
    pw_init(NULL, NULL);
}

static void ensure_pw_init(void) {
    pthread_once(&g_pw_once, pw_init_once_cb);
}

static void set_err(char *err, size_t err_len, const char *msg) {
    if (!err || err_len == 0) return;
    snprintf(err, err_len, "%s", msg ? msg : "unknown error");
}

static int spa_video_to_oplus_fmt(enum spa_video_format fmt) {
    switch (fmt) {
        case SPA_VIDEO_FORMAT_BGRx: return OPLUS_PIX_BGRX;
        case SPA_VIDEO_FORMAT_BGRA: return OPLUS_PIX_BGRA;
        case SPA_VIDEO_FORMAT_RGBx: return OPLUS_PIX_RGBX;
        case SPA_VIDEO_FORMAT_RGBA: return OPLUS_PIX_RGBA;
        case SPA_VIDEO_FORMAT_NV12: return OPLUS_PIX_NV12;
        case SPA_VIDEO_FORMAT_I420: return OPLUS_PIX_I420;
        default: return -1;
    }
}

/* =========================== PIPEWIRE VIDEO CAPTURE =========================== */

typedef struct CaptureSlot {
    uint8_t *data;
    size_t cap;
    size_t len;
    uint32_t width;
    uint32_t height;
    int fmt;
    size_t plane_offset[3];
    uint32_t plane_stride[3];
} CaptureSlot;

typedef struct OplusPwCapture {
    struct pw_thread_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct spa_hook core_listener;
    struct pw_stream *stream;
    struct spa_hook stream_listener;

    pthread_mutex_t mu;
    pthread_cond_t cond;

    int negotiated;
    uint32_t width;
    uint32_t height;
    int fmt;

    int failed;
    char error_msg[256];

    /* Triple-buffered frame handoff: PipeWire writes to `staging`, swaps with `latest`;
     * caller swaps `latest` with `readout` and reads without holding the lock. */
    CaptureSlot slots[3];
    int staging_idx;
    int latest_idx;
    int readout_idx;
    int has_latest;
} OplusPwCapture;

static int slot_ensure_cap(CaptureSlot *slot, size_t needed) {
    if (needed <= slot->cap) return 0;
    uint8_t *grown = realloc(slot->data, needed);
    if (!grown) return -1;
    slot->data = grown;
    slot->cap = needed;
    return 0;
}

static void capture_set_error(OplusPwCapture *cap, const char *msg) {
    pthread_mutex_lock(&cap->mu);
    if (!cap->failed) {
        cap->failed = 1;
        snprintf(cap->error_msg, sizeof(cap->error_msg), "%s", msg ? msg : "PipeWire capture error");
    }
    pthread_cond_broadcast(&cap->cond);
    pthread_mutex_unlock(&cap->mu);
}

static void on_core_error(void *userdata, uint32_t id, int seq, int res, const char *message) {
    (void)id;
    (void)seq;
    (void)res;
    OplusPwCapture *cap = userdata;
    capture_set_error(cap, message ? message : "PipeWire core error");
}

static const struct pw_core_events g_core_events = {
    PW_VERSION_CORE_EVENTS,
    .error = on_core_error,
};

static void on_capture_state_changed(void *userdata, enum pw_stream_state old,
                                     enum pw_stream_state state, const char *error) {
    (void)old;
    OplusPwCapture *cap = userdata;
    if (state == PW_STREAM_STATE_ERROR) {
        capture_set_error(cap, error ? error : "PipeWire capture stream entered error state");
    }
}

static void on_capture_param_changed(void *userdata, uint32_t id, const struct spa_pod *param) {
    OplusPwCapture *cap = userdata;
    if (!param || id != SPA_PARAM_Format) return;

    struct spa_video_info info;
    memset(&info, 0, sizeof(info));
    if (spa_format_parse(param, &info.media_type, &info.media_subtype) < 0) return;
    if (info.media_type != SPA_MEDIA_TYPE_video || info.media_subtype != SPA_MEDIA_SUBTYPE_raw) return;
    if (spa_format_video_raw_parse(param, &info.info.raw) < 0) return;

    int oplus_fmt = spa_video_to_oplus_fmt(info.info.raw.format);
    if (oplus_fmt < 0 || info.info.raw.size.width == 0 || info.info.raw.size.height == 0) {
        return;
    }

    uint8_t params_buf[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(params_buf, sizeof(params_buf));
    const struct spa_pod *params[1];
    /* Request CPU-readable memory buffers (MemFd/MemPtr) so we don't depend on EGL/DMABuf import. */
    params[0] = spa_pod_builder_add_object(
        &b,
        SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(4, 2, 8),
        SPA_PARAM_BUFFERS_dataType, SPA_POD_CHOICE_FLAGS_Int((1 << SPA_DATA_MemFd) | (1 << SPA_DATA_MemPtr)));
    pw_stream_update_params(cap->stream, params, 1);

    pthread_mutex_lock(&cap->mu);
    cap->width = info.info.raw.size.width;
    cap->height = info.info.raw.size.height;
    cap->fmt = oplus_fmt;
    cap->negotiated = 1;
    pthread_cond_broadcast(&cap->cond);
    pthread_mutex_unlock(&cap->mu);
}

static void on_capture_process(void *userdata) {
    OplusPwCapture *cap = userdata;
    struct pw_buffer *pw_buf = pw_stream_dequeue_buffer(cap->stream);
    if (!pw_buf) return;

    struct spa_buffer *spa_buf = pw_buf->buffer;
    if (!spa_buf || spa_buf->n_datas == 0) {
        pw_stream_queue_buffer(cap->stream, pw_buf);
        return;
    }

    pthread_mutex_lock(&cap->mu);
    int negotiated = cap->negotiated;
    uint32_t width = cap->width;
    uint32_t height = cap->height;
    int fmt = cap->fmt;
    int staging = cap->staging_idx;
    pthread_mutex_unlock(&cap->mu);

    if (!negotiated || width == 0 || height == 0) {
        pw_stream_queue_buffer(cap->stream, pw_buf);
        return;
    }

    CaptureSlot *slot = &cap->slots[staging];
    int copied = 0;

    if (fmt == OPLUS_PIX_BGRX || fmt == OPLUS_PIX_BGRA ||
        fmt == OPLUS_PIX_RGBX || fmt == OPLUS_PIX_RGBA) {
        struct spa_data *d = &spa_buf->datas[0];
        uint32_t chunk_size = d->chunk ? d->chunk->size : 0;
        uint32_t chunk_off = d->chunk ? d->chunk->offset : 0;
        int32_t stride = (d->chunk && d->chunk->stride > 0) ? d->chunk->stride : (int32_t)(width * 4u);
        uint8_t *mapped = NULL;
        size_t map_len = 0;
        const uint8_t *base = NULL;

        if (d->data) {
            base = (const uint8_t *)d->data + chunk_off;
        } else if (d->type == SPA_DATA_MemFd && d->fd >= 0 && d->maxsize > 0) {
            map_len = (size_t)d->mapoffset + (size_t)d->maxsize;
            mapped = mmap(NULL, map_len, PROT_READ, MAP_SHARED, d->fd, 0);
            if (mapped != MAP_FAILED) {
                base = mapped + d->mapoffset + chunk_off;
            } else {
                mapped = NULL;
            }
        }

        size_t min_row = (size_t)width * 4u;
        size_t needed = (size_t)stride * (size_t)height;
        if (base && chunk_size > 0 && (size_t)stride >= min_row && needed > 0 &&
            (size_t)chunk_off + needed <= (size_t)d->maxsize &&
            slot_ensure_cap(slot, needed) == 0) {
            memcpy(slot->data, base, needed);
            slot->len = needed;
            slot->width = width;
            slot->height = height;
            slot->fmt = fmt;
            slot->plane_offset[0] = 0;
            slot->plane_stride[0] = (uint32_t)stride;
            slot->plane_offset[1] = 0;
            slot->plane_stride[1] = 0;
            slot->plane_offset[2] = 0;
            slot->plane_stride[2] = 0;
            copied = 1;
        }
        if (mapped) munmap(mapped, map_len);
    } else if (fmt == OPLUS_PIX_NV12 && width >= 2 && height >= 2) {
        uint32_t n_datas = spa_buf->n_datas;
        struct spa_data *d0 = &spa_buf->datas[0];
        uint32_t chroma_h = (height + 1u) / 2u;
        if (d0->data && d0->chunk && d0->chunk->size > 0) {
            uint32_t y_stride = d0->chunk->stride > 0 ? (uint32_t)d0->chunk->stride : width;
            size_t y_bytes = (size_t)y_stride * (size_t)height;
            if (y_stride >= width && n_datas >= 2 && spa_buf->datas[1].data && spa_buf->datas[1].chunk) {
                struct spa_data *d1 = &spa_buf->datas[1];
                uint32_t uv_stride = d1->chunk->stride > 0 ? (uint32_t)d1->chunk->stride : width;
                size_t uv_bytes = (size_t)uv_stride * (size_t)chroma_h;
                size_t total = y_bytes + uv_bytes;
                if (uv_stride >= width &&
                    (size_t)d0->chunk->offset + y_bytes <= (size_t)d0->maxsize &&
                    (size_t)d1->chunk->offset + uv_bytes <= (size_t)d1->maxsize &&
                    slot_ensure_cap(slot, total) == 0) {
                    memcpy(slot->data, (const uint8_t *)d0->data + d0->chunk->offset, y_bytes);
                    memcpy(slot->data + y_bytes, (const uint8_t *)d1->data + d1->chunk->offset, uv_bytes);
                    slot->len = total;
                    slot->width = width;
                    slot->height = height;
                    slot->fmt = fmt;
                    slot->plane_offset[0] = 0;
                    slot->plane_stride[0] = y_stride;
                    slot->plane_offset[1] = y_bytes;
                    slot->plane_stride[1] = uv_stride;
                    slot->plane_offset[2] = 0;
                    slot->plane_stride[2] = 0;
                    copied = 1;
                }
            } else if (y_stride >= width) {
                /* Single contiguous NV12 buffer (Y followed immediately by UV). */
                size_t total = y_bytes + (size_t)y_stride * (size_t)chroma_h;
                if ((size_t)d0->chunk->offset + total <= (size_t)d0->maxsize &&
                    slot_ensure_cap(slot, total) == 0) {
                    memcpy(slot->data, (const uint8_t *)d0->data + d0->chunk->offset, total);
                    slot->len = total;
                    slot->width = width;
                    slot->height = height;
                    slot->fmt = fmt;
                    slot->plane_offset[0] = 0;
                    slot->plane_stride[0] = y_stride;
                    slot->plane_offset[1] = y_bytes;
                    slot->plane_stride[1] = y_stride;
                    slot->plane_offset[2] = 0;
                    slot->plane_stride[2] = 0;
                    copied = 1;
                }
            }
        }
    } else if (fmt == OPLUS_PIX_I420 && width >= 2 && height >= 2) {
        struct spa_data *d0 = &spa_buf->datas[0];
        uint32_t chroma_w = (width + 1u) / 2u;
        uint32_t chroma_h = (height + 1u) / 2u;
        if (d0->data && d0->chunk && d0->chunk->size > 0) {
            uint32_t y_stride = d0->chunk->stride > 0 ? (uint32_t)d0->chunk->stride : width;
            size_t y_bytes = (size_t)y_stride * (size_t)height;
            if (y_stride >= width && spa_buf->n_datas >= 3 &&
                spa_buf->datas[1].data && spa_buf->datas[2].data &&
                spa_buf->datas[1].chunk && spa_buf->datas[2].chunk) {
                struct spa_data *d1 = &spa_buf->datas[1];
                struct spa_data *d2 = &spa_buf->datas[2];
                uint32_t u_stride = d1->chunk->stride > 0 ? (uint32_t)d1->chunk->stride : chroma_w;
                uint32_t v_stride = d2->chunk->stride > 0 ? (uint32_t)d2->chunk->stride : chroma_w;
                size_t u_bytes = (size_t)u_stride * (size_t)chroma_h;
                size_t v_bytes = (size_t)v_stride * (size_t)chroma_h;
                size_t total = y_bytes + u_bytes + v_bytes;
                if (u_stride >= chroma_w && v_stride >= chroma_w &&
                    (size_t)d0->chunk->offset + y_bytes <= (size_t)d0->maxsize &&
                    (size_t)d1->chunk->offset + u_bytes <= (size_t)d1->maxsize &&
                    (size_t)d2->chunk->offset + v_bytes <= (size_t)d2->maxsize &&
                    slot_ensure_cap(slot, total) == 0) {
                    memcpy(slot->data, (const uint8_t *)d0->data + d0->chunk->offset, y_bytes);
                    memcpy(slot->data + y_bytes, (const uint8_t *)d1->data + d1->chunk->offset, u_bytes);
                    memcpy(slot->data + y_bytes + u_bytes, (const uint8_t *)d2->data + d2->chunk->offset, v_bytes);
                    slot->len = total;
                    slot->width = width;
                    slot->height = height;
                    slot->fmt = fmt;
                    slot->plane_offset[0] = 0;
                    slot->plane_stride[0] = y_stride;
                    slot->plane_offset[1] = y_bytes;
                    slot->plane_stride[1] = u_stride;
                    slot->plane_offset[2] = y_bytes + u_bytes;
                    slot->plane_stride[2] = v_stride;
                    copied = 1;
                }
            } else if (y_stride >= width) {
                uint32_t uv_stride = (y_stride + 1u) / 2u;
                size_t uv_bytes = (size_t)uv_stride * (size_t)chroma_h;
                size_t total = y_bytes + uv_bytes * 2;
                if (uv_stride >= chroma_w &&
                    (size_t)d0->chunk->offset + total <= (size_t)d0->maxsize &&
                    slot_ensure_cap(slot, total) == 0) {
                    memcpy(slot->data, (const uint8_t *)d0->data + d0->chunk->offset, total);
                    slot->len = total;
                    slot->width = width;
                    slot->height = height;
                    slot->fmt = fmt;
                    slot->plane_offset[0] = 0;
                    slot->plane_stride[0] = y_stride;
                    slot->plane_offset[1] = y_bytes;
                    slot->plane_stride[1] = uv_stride;
                    slot->plane_offset[2] = y_bytes + uv_bytes;
                    slot->plane_stride[2] = uv_stride;
                    copied = 1;
                }
            }
        }
    }

    pw_stream_queue_buffer(cap->stream, pw_buf);

    if (copied) {
        pthread_mutex_lock(&cap->mu);
        int tmp = cap->latest_idx;
        cap->latest_idx = cap->staging_idx;
        cap->staging_idx = tmp;
        cap->has_latest = 1;
        pthread_mutex_unlock(&cap->mu);
    }
}

static const struct pw_stream_events g_capture_events = {
    PW_VERSION_STREAM_EVENTS,
    .state_changed = on_capture_state_changed,
    .param_changed = on_capture_param_changed,
    .process = on_capture_process,
};

OplusPwCapture *oplus_pw_capture_start(int portal_fd, uint32_t node_id,
                                       uint32_t pin_w, uint32_t pin_h,
                                       char *err, size_t err_len) {
    ensure_pw_init();

    int dup_fd = fcntl(portal_fd, F_DUPFD_CLOEXEC, 0);
    if (dup_fd < 0) {
        set_err(err, err_len, "fcntl(F_DUPFD_CLOEXEC) failed");
        return NULL;
    }

    OplusPwCapture *cap = calloc(1, sizeof(*cap));
    if (!cap) {
        close(dup_fd);
        set_err(err, err_len, "out of memory allocating PipeWire capture");
        return NULL;
    }
    cap->staging_idx = 0;
    cap->latest_idx = 1;
    cap->readout_idx = 2;

    pthread_mutex_init(&cap->mu, NULL);
    pthread_condattr_t condattr;
    pthread_condattr_init(&condattr);
    pthread_condattr_setclock(&condattr, CLOCK_MONOTONIC);
    pthread_cond_init(&cap->cond, &condattr);
    pthread_condattr_destroy(&condattr);

    cap->loop = pw_thread_loop_new("oplus-pw-capture", NULL);
    if (!cap->loop) {
        close(dup_fd);
        set_err(err, err_len, "pw_thread_loop_new failed");
        goto fail;
    }

    cap->context = pw_context_new(pw_thread_loop_get_loop(cap->loop), NULL, 0);
    if (!cap->context) {
        close(dup_fd);
        set_err(err, err_len, "pw_context_new failed");
        goto fail;
    }

    if (pw_thread_loop_start(cap->loop) < 0) {
        close(dup_fd);
        set_err(err, err_len, "pw_thread_loop_start failed");
        goto fail;
    }

    pw_thread_loop_lock(cap->loop);

    /* pw_context_connect_fd takes ownership of dup_fd and closes it even on error. */
    cap->core = pw_context_connect_fd(cap->context, dup_fd, NULL, 0);
    if (!cap->core) {
        pw_thread_loop_unlock(cap->loop);
        set_err(err, err_len, "pw_context_connect_fd failed");
        goto fail;
    }
    pw_core_add_listener(cap->core, &cap->core_listener, &g_core_events, cap);

    struct pw_properties *props = pw_properties_new(
        PW_KEY_MEDIA_TYPE, "Video",
        PW_KEY_MEDIA_CATEGORY, "Capture",
        PW_KEY_MEDIA_ROLE, "Screen",
        NULL);
    cap->stream = pw_stream_new(cap->core, "oplus-connect-capture", props);
    if (!cap->stream) {
        pw_thread_loop_unlock(cap->loop);
        set_err(err, err_len, "pw_stream_new failed");
        goto fail;
    }
    pw_stream_add_listener(cap->stream, &cap->stream_listener, &g_capture_events, cap);

    uint8_t params_buf[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(params_buf, sizeof(params_buf));
    struct spa_pod_frame f;
    spa_pod_builder_push_object(&b, &f, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat);
    spa_pod_builder_add(&b,
                        SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video),
                        SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw),
                        SPA_FORMAT_VIDEO_format, SPA_POD_CHOICE_ENUM_Id(
                            7,
                            SPA_VIDEO_FORMAT_BGRx,
                            SPA_VIDEO_FORMAT_BGRx,
                            SPA_VIDEO_FORMAT_BGRA,
                            SPA_VIDEO_FORMAT_RGBx,
                            SPA_VIDEO_FORMAT_RGBA,
                            SPA_VIDEO_FORMAT_NV12,
                            SPA_VIDEO_FORMAT_I420),
                        0);
    if (pin_w > 0 && pin_h > 0) {
        uint32_t pw = (pin_w & ~1u);
        uint32_t ph = (pin_h & ~1u);
        if (pw < 2) pw = 2;
        if (ph < 2) ph = 2;
        spa_pod_builder_add(&b,
                            SPA_FORMAT_VIDEO_size, SPA_POD_Rectangle(&SPA_RECTANGLE(pw, ph)),
                            0);
    } else {
        spa_pod_builder_add(&b,
                            SPA_FORMAT_VIDEO_size, SPA_POD_CHOICE_RANGE_Rectangle(
                                &SPA_RECTANGLE(1920, 1080),
                                &SPA_RECTANGLE(1, 1),
                                &SPA_RECTANGLE(8192, 8192)),
                            0);
    }
    spa_pod_builder_add(&b,
                        SPA_FORMAT_VIDEO_framerate, SPA_POD_CHOICE_RANGE_Fraction(
                            &SPA_FRACTION(60, 1),
                            &SPA_FRACTION(0, 1),
                            &SPA_FRACTION(120, 1)),
                        0);
    const struct spa_pod *params[1];
    params[0] = spa_pod_builder_pop(&b, &f);

    int rc = pw_stream_connect(cap->stream,
                               PW_DIRECTION_INPUT,
                               node_id,
                               PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS,
                               params, 1);
    pw_thread_loop_unlock(cap->loop);
    if (rc < 0) {
        set_err(err, err_len, "pw_stream_connect failed");
        goto fail;
    }

    return cap;

fail:
    if (cap->loop) {
        pw_thread_loop_stop(cap->loop);
        if (cap->stream) pw_stream_destroy(cap->stream);
        if (cap->core) pw_core_disconnect(cap->core);
        if (cap->context) pw_context_destroy(cap->context);
        pw_thread_loop_destroy(cap->loop);
    }
    pthread_cond_destroy(&cap->cond);
    pthread_mutex_destroy(&cap->mu);
    free(cap);
    return NULL;
}

int oplus_pw_capture_wait_negotiated(OplusPwCapture *cap, uint32_t timeout_ms,
                                     uint32_t *out_w, uint32_t *out_h, int *out_fmt,
                                     char *err, size_t err_len) {
    if (!cap) return -1;

    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    ts.tv_sec += timeout_ms / 1000;
    ts.tv_nsec += (long)(timeout_ms % 1000) * 1000000L;
    if (ts.tv_nsec >= 1000000000L) {
        ts.tv_sec += 1;
        ts.tv_nsec -= 1000000000L;
    }

    pthread_mutex_lock(&cap->mu);
    while (!cap->negotiated && !cap->failed) {
        int rc = pthread_cond_timedwait(&cap->cond, &cap->mu, &ts);
        if (rc == ETIMEDOUT) break;
    }
    int failed = cap->failed;
    int negotiated = cap->negotiated;
    if (failed) {
        set_err(err, err_len, cap->error_msg);
    } else if (negotiated) {
        if (out_w) *out_w = cap->width;
        if (out_h) *out_h = cap->height;
        if (out_fmt) *out_fmt = cap->fmt;
    }
    pthread_mutex_unlock(&cap->mu);

    if (failed) return -1;
    return negotiated ? 1 : 0;
}

int oplus_pw_capture_error(OplusPwCapture *cap, char *err, size_t err_len) {
    if (!cap) return 0;
    pthread_mutex_lock(&cap->mu);
    int failed = cap->failed;
    if (failed) set_err(err, err_len, cap->error_msg);
    pthread_mutex_unlock(&cap->mu);
    return failed;
}

typedef struct OplusCapturedView {
    const uint8_t *plane0;
    uint32_t stride0;
    const uint8_t *plane1;
    uint32_t stride1;
    const uint8_t *plane2;
    uint32_t stride2;
    uint32_t width;
    uint32_t height;
    int fmt;
} OplusCapturedView;

int oplus_pw_capture_take_latest(OplusPwCapture *cap, OplusCapturedView *out) {
    if (!cap || !out) return 0;

    pthread_mutex_lock(&cap->mu);
    if (!cap->has_latest) {
        pthread_mutex_unlock(&cap->mu);
        return 0;
    }
    int tmp = cap->readout_idx;
    cap->readout_idx = cap->latest_idx;
    cap->latest_idx = tmp;
    cap->has_latest = 0;
    int idx = cap->readout_idx;
    pthread_mutex_unlock(&cap->mu);

    const CaptureSlot *slot = &cap->slots[idx];
    if (!slot->data || slot->len == 0) return 0;

    out->plane0 = slot->data + slot->plane_offset[0];
    out->stride0 = slot->plane_stride[0];
    out->plane1 = slot->plane_stride[1] ? (slot->data + slot->plane_offset[1]) : NULL;
    out->stride1 = slot->plane_stride[1];
    out->plane2 = slot->plane_stride[2] ? (slot->data + slot->plane_offset[2]) : NULL;
    out->stride2 = slot->plane_stride[2];
    out->width = slot->width;
    out->height = slot->height;
    out->fmt = slot->fmt;
    return 1;
}

int oplus_pw_capture_current_view(OplusPwCapture *cap, OplusCapturedView *out) {
    if (!cap || !out) return 0;
    const CaptureSlot *slot = &cap->slots[cap->readout_idx];
    if (!slot->data || slot->len == 0) return 0;

    out->plane0 = slot->data + slot->plane_offset[0];
    out->stride0 = slot->plane_stride[0];
    out->plane1 = slot->plane_stride[1] ? (slot->data + slot->plane_offset[1]) : NULL;
    out->stride1 = slot->plane_stride[1];
    out->plane2 = slot->plane_stride[2] ? (slot->data + slot->plane_offset[2]) : NULL;
    out->stride2 = slot->plane_stride[2];
    out->width = slot->width;
    out->height = slot->height;
    out->fmt = slot->fmt;
    return 1;
}

void oplus_pw_capture_stop(OplusPwCapture *cap) {
    if (!cap) return;
    if (cap->loop) {
        pw_thread_loop_stop(cap->loop);
        if (cap->stream) pw_stream_destroy(cap->stream);
        if (cap->core) pw_core_disconnect(cap->core);
        if (cap->context) pw_context_destroy(cap->context);
        pw_thread_loop_destroy(cap->loop);
    }
    for (int i = 0; i < 3; i++) {
        free(cap->slots[i].data);
    }
    pthread_cond_destroy(&cap->cond);
    pthread_mutex_destroy(&cap->mu);
    free(cap);
}

/* =========================== PIPEWIRE + OPUS AUDIO =========================== */

#define AUDIO_SAMPLE_RATE 48000
#define AUDIO_CHANNELS 2
#define AUDIO_FRAME_BYTES (AUDIO_CHANNELS * (int)sizeof(int16_t))
/* 200 ms ring buffer (9600 stereo frames); keep max queued latency <= 150 ms. */
#define AUDIO_RING_FRAMES 9600
#define AUDIO_MAX_BACKLOG_FRAMES 7200
#define OPUS_MAX_FRAME_SAMPLES 5760

typedef struct OplusPwAudio {
    OpusDecoder *opus;
    struct pw_thread_loop *loop;
    struct pw_stream *stream;
    struct spa_hook stream_listener;

    pthread_mutex_t mu;
    int16_t ring[AUDIO_RING_FRAMES * AUDIO_CHANNELS];
    size_t read_pos;
    size_t count;

    int16_t decode_buf[OPUS_MAX_FRAME_SAMPLES * AUDIO_CHANNELS];
} OplusPwAudio;

static void on_audio_process(void *userdata) {
    OplusPwAudio *audio = userdata;
    struct pw_buffer *pw_buf = pw_stream_dequeue_buffer(audio->stream);
    if (!pw_buf) return;

    struct spa_buffer *spa_buf = pw_buf->buffer;
    if (!spa_buf || spa_buf->n_datas == 0 || !spa_buf->datas[0].data) {
        pw_stream_queue_buffer(audio->stream, pw_buf);
        return;
    }

    struct spa_data *d = &spa_buf->datas[0];
    int16_t *dst = (int16_t *)d->data;
    size_t max_frames = d->maxsize / AUDIO_FRAME_BYTES;
    size_t n_frames = max_frames;
    if (pw_buf->requested > 0) {
        n_frames = (size_t)pw_buf->requested < max_frames ? (size_t)pw_buf->requested : max_frames;
    } else if (n_frames > 960) {
        n_frames = 960; /* 20 ms cap when graph did not specify requested frames */
    }

    pthread_mutex_lock(&audio->mu);
    size_t avail = audio->count;
    size_t to_copy = avail < n_frames ? avail : n_frames;
    if (to_copy > 0) {
        size_t first = AUDIO_RING_FRAMES - audio->read_pos;
        if (first > to_copy) first = to_copy;
        memcpy(dst,
               &audio->ring[audio->read_pos * AUDIO_CHANNELS],
               first * AUDIO_FRAME_BYTES);
        size_t second = to_copy - first;
        if (second > 0) {
            memcpy(dst + first * AUDIO_CHANNELS,
                   &audio->ring[0],
                   second * AUDIO_FRAME_BYTES);
        }
        audio->read_pos = (audio->read_pos + to_copy) % AUDIO_RING_FRAMES;
        audio->count -= to_copy;
    }
    pthread_mutex_unlock(&audio->mu);

    if (to_copy < n_frames) {
        memset(dst + to_copy * AUDIO_CHANNELS, 0, (n_frames - to_copy) * AUDIO_FRAME_BYTES);
    }

    d->chunk->offset = 0;
    d->chunk->stride = AUDIO_FRAME_BYTES;
    d->chunk->size = (uint32_t)(n_frames * AUDIO_FRAME_BYTES);
    pw_stream_queue_buffer(audio->stream, pw_buf);
}

static const struct pw_stream_events g_audio_events = {
    PW_VERSION_STREAM_EVENTS,
    .process = on_audio_process,
};

int oplus_pw_audio_probe(char *err, size_t err_len) {
    ensure_pw_init();
    int opus_err = 0;
    OpusDecoder *dec = opus_decoder_create(AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, &opus_err);
    if (!dec || opus_err != OPUS_OK) {
        set_err(err, err_len, "opus_decoder_create failed");
        return -1;
    }
    opus_decoder_destroy(dec);

    struct pw_thread_loop *loop = pw_thread_loop_new("oplus-pw-probe", NULL);
    if (!loop) {
        set_err(err, err_len, "pw_thread_loop_new failed");
        return -1;
    }
    pw_thread_loop_destroy(loop);
    return 0;
}

OplusPwAudio *oplus_pw_audio_create(char *err, size_t err_len) {
    ensure_pw_init();

    OplusPwAudio *audio = calloc(1, sizeof(*audio));
    if (!audio) {
        set_err(err, err_len, "out of memory allocating PipeWire audio player");
        return NULL;
    }

    int opus_err = 0;
    audio->opus = opus_decoder_create(AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, &opus_err);
    if (!audio->opus || opus_err != OPUS_OK) {
        set_err(err, err_len, "opus_decoder_create failed");
        free(audio);
        return NULL;
    }

    pthread_mutex_init(&audio->mu, NULL);

    audio->loop = pw_thread_loop_new("oplus-pw-audio", NULL);
    if (!audio->loop) {
        set_err(err, err_len, "pw_thread_loop_new failed");
        goto fail;
    }

    struct pw_properties *props = pw_properties_new(
        PW_KEY_MEDIA_TYPE, "Audio",
        PW_KEY_MEDIA_CATEGORY, "Playback",
        PW_KEY_MEDIA_ROLE, "Communication",
        PW_KEY_APP_NAME, "OPLUS Connect",
        PW_KEY_NODE_NAME, "oplus-connect-cast-audio",
        PW_KEY_NODE_LATENCY, "480/48000",
        NULL);
    audio->stream = pw_stream_new_simple(
        pw_thread_loop_get_loop(audio->loop),
        "OPLUS Connect Audio",
        props,
        &g_audio_events,
        audio);
    if (!audio->stream) {
        set_err(err, err_len, "pw_stream_new_simple failed");
        goto fail;
    }

    uint8_t params_buf[512];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(params_buf, sizeof(params_buf));
    struct spa_audio_info_raw info;
    memset(&info, 0, sizeof(info));
    info.format = SPA_AUDIO_FORMAT_S16_LE;
    info.rate = AUDIO_SAMPLE_RATE;
    info.channels = AUDIO_CHANNELS;
    info.position[0] = SPA_AUDIO_CHANNEL_FL;
    info.position[1] = SPA_AUDIO_CHANNEL_FR;

    const struct spa_pod *params[1];
    params[0] = spa_format_audio_raw_build(&b, SPA_PARAM_EnumFormat, &info);

    int rc = pw_stream_connect(
        audio->stream,
        PW_DIRECTION_OUTPUT,
        PW_ID_ANY,
        PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS | PW_STREAM_FLAG_RT_PROCESS,
        params, 1);
    if (rc < 0) {
        set_err(err, err_len, "pw_stream_connect(audio) failed");
        goto fail;
    }

    if (pw_thread_loop_start(audio->loop) < 0) {
        set_err(err, err_len, "pw_thread_loop_start(audio) failed");
        goto fail;
    }

    return audio;

fail:
    if (audio->loop) {
        pw_thread_loop_stop(audio->loop);
        if (audio->stream) pw_stream_destroy(audio->stream);
        pw_thread_loop_destroy(audio->loop);
    }
    if (audio->opus) opus_decoder_destroy(audio->opus);
    pthread_mutex_destroy(&audio->mu);
    free(audio);
    return NULL;
}

int oplus_pw_audio_push_opus(OplusPwAudio *audio, const uint8_t *packet, size_t len,
                             char *err, size_t err_len) {
    if (!audio || !packet || len == 0) return 0;

    int decoded = opus_decode(audio->opus, packet, (opus_int32)len,
                              audio->decode_buf, OPUS_MAX_FRAME_SAMPLES, 0);
    if (decoded < 0) {
        set_err(err, err_len, opus_strerror(decoded));
        return -1;
    }
    if (decoded == 0) return 0;

    size_t n_frames = (size_t)decoded;
    if (n_frames > AUDIO_RING_FRAMES) {
        n_frames = AUDIO_RING_FRAMES;
    }

    pthread_mutex_lock(&audio->mu);
    if (audio->count + n_frames > AUDIO_MAX_BACKLOG_FRAMES) {
        size_t overflow = (audio->count + n_frames) - AUDIO_MAX_BACKLOG_FRAMES;
        if (overflow >= audio->count) {
            audio->read_pos = (audio->read_pos + audio->count) % AUDIO_RING_FRAMES;
            audio->count = 0;
        } else {
            audio->read_pos = (audio->read_pos + overflow) % AUDIO_RING_FRAMES;
            audio->count -= overflow;
        }
    }

    size_t write_pos = (audio->read_pos + audio->count) % AUDIO_RING_FRAMES;
    size_t first = AUDIO_RING_FRAMES - write_pos;
    if (first > n_frames) first = n_frames;
    memcpy(&audio->ring[write_pos * AUDIO_CHANNELS],
           audio->decode_buf,
           first * AUDIO_FRAME_BYTES);
    size_t second = n_frames - first;
    if (second > 0) {
        memcpy(&audio->ring[0],
               audio->decode_buf + first * AUDIO_CHANNELS,
               second * AUDIO_FRAME_BYTES);
    }
    audio->count += n_frames;
    pthread_mutex_unlock(&audio->mu);

    return decoded;
}

void oplus_pw_audio_destroy(OplusPwAudio *audio) {
    if (!audio) return;
    if (audio->loop) {
        pw_thread_loop_stop(audio->loop);
        if (audio->stream) pw_stream_destroy(audio->stream);
        pw_thread_loop_destroy(audio->loop);
    }
    if (audio->opus) opus_decoder_destroy(audio->opus);
    pthread_mutex_destroy(&audio->mu);
    free(audio);
}
