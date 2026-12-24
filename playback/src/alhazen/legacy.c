// Keep FFmpeg structures on this side of the interface. Load only matching ABI versions.
#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/time.h>
#include <libswscale/swscale.h>
#include <libswresample/swresample.h>
#include "adapter.h"

#ifdef PH_MAJOR
_Static_assert(LIBAVFORMAT_VERSION_MAJOR == PH_MAJOR, "Incorrect FFmpeg headers");
#endif

#define FORMAT(X) X(avformat_alloc_context) X(avformat_open_input) X(avformat_find_stream_info) \
    X(av_find_best_stream) X(avformat_close_input) X(av_read_frame) X(av_seek_frame)
#define CODEC(X) X(avcodec_find_decoder) X(avcodec_alloc_context3) X(avcodec_parameters_to_context) \
    X(avcodec_open2) X(avcodec_free_context) X(avcodec_flush_buffers) X(avcodec_send_packet) \
    X(avcodec_receive_frame) X(av_packet_alloc) X(av_packet_free) X(av_packet_unref) X(av_new_packet) \
    X(avcodec_get_hw_config) X(avcodec_default_get_format)
#define UTIL(X) X(av_dict_set) X(av_dict_free) X(av_rescale_q) X(av_frame_alloc) X(av_frame_free) \
    X(av_frame_unref) X(av_hwdevice_ctx_create) X(av_hwframe_transfer_data) X(av_gettime_relative)
#define SCALE(X) X(sws_getCachedContext) X(sws_scale) X(sws_freeContext)
#define RESAMPLE(X) X(swr_alloc_set_opts2) X(swr_init) X(swr_convert) X(swr_free)
#define DECLARE(name) __typeof__(&name) name;
static struct { FORMAT(DECLARE) CODEC(DECLARE) UTIL(DECLARE) SCALE(DECLARE) RESAMPLE(DECLARE) } api;

#define STR1(x) #x
#define STR(x) STR1(x)
#define LOAD(name) if (!(api.name = dlsym(handle, #name))) { missing = #name; goto fail; }
#define LIB(name, version, symbols) do { \
    const char *soname = "lib" name ".so." STR(version); \
    void *handle = dlopen(soname, RTLD_NOW | RTLD_LOCAL); \
    if (!handle) { missing = soname; goto fail; } \
    handles[count++] = handle; \
    unsigned (*version_fn)(void) = dlsym(handle, name "_version"); \
    if (!version_fn || (version_fn() >> 16) != (version)) { missing = soname; goto fail; } \
    symbols(LOAD) \
} while (0)

// Rust calls this once. Decoder threads share the function table for the life of the process.
static const char *ph_load(void) {
    void *handles[5];
    int count = 0;
    const char *missing;
    LIB("avformat", LIBAVFORMAT_VERSION_MAJOR, FORMAT);
    LIB("avcodec", LIBAVCODEC_VERSION_MAJOR, CODEC);
    LIB("avutil", LIBAVUTIL_VERSION_MAJOR, UTIL);
    LIB("swscale", LIBSWSCALE_VERSION_MAJOR, SCALE);
    LIB("swresample", LIBSWRESAMPLE_VERSION_MAJOR, RESAMPLE);
    return NULL;
fail:
    while (count) dlclose(handles[--count]);
    return missing;
}

struct Input {
    AVFormatContext *fmt;
    AVPacket *packet;
    int video, audio;
    int64_t start, deadline;
    int (*cancelled)(const void *);
    const void *token;
};

static int interrupt(void *opaque) {
    Input *in = opaque;
    return in->cancelled(in->token) || api.av_gettime_relative() >= in->deadline;
}

static void ph_close(Input *in) {
    if (!in) return;
    api.avformat_close_input(&in->fmt);
    api.av_packet_free(&in->packet);
    free(in);
}

static Input *ph_open(const char *path, const char *formats, int audio, Info *info, Cancel cancelled, const void *token) {
    Input *in = calloc(1, sizeof(*in));
    if (!in) return NULL;
    in->fmt = api.avformat_alloc_context();
    in->packet = api.av_packet_alloc();
    if (!in->fmt || !in->packet) goto fail;
    in->cancelled = cancelled;
    in->token = token;
    in->deadline = api.av_gettime_relative() + 12000000;
    in->fmt->interrupt_callback = (AVIOInterruptCB){interrupt, in};
    in->fmt->probesize = 524288;
    in->fmt->max_analyze_duration = 1000000;
    in->fmt->flags |= AVFMT_FLAG_GENPTS;
    AVDictionary *opts = NULL;
    int rc = api.av_dict_set(&opts, "protocol_whitelist", "file", 0);
    if (rc >= 0) rc = api.av_dict_set(&opts, "format_whitelist", formats, 0);
    if (rc >= 0) rc = api.avformat_open_input(&in->fmt, path, NULL, &opts);
    api.av_dict_free(&opts);
    if (rc < 0 || api.avformat_find_stream_info(in->fmt, NULL) < 0) goto fail;
    AVFormatContext *f = in->fmt;
    in->video = api.av_find_best_stream(f, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (in->video < 0 || (f->streams[in->video]->disposition & AV_DISPOSITION_ATTACHED_PIC)) goto fail;
    AVCodecParameters *v = f->streams[in->video]->codecpar;
    if (v->width <= 0 || v->height <= 0 || (int64_t)v->width * v->height > 33554432) goto fail;
    info->width = v->width;
    info->height = v->height;
    info->duration = f->duration;
    info->seekable = f->pb && (f->pb->seekable & AVIO_SEEKABLE_NORMAL);
    in->start = f->start_time == AV_NOPTS_VALUE ? 0 : f->start_time;
    in->audio = audio ? api.av_find_best_stream(f, AVMEDIA_TYPE_AUDIO, -1, in->video, NULL, 0) : -1;
    if (in->audio >= 0) info->rate = f->streams[in->audio]->codecpar->sample_rate;
    return in;
fail:
    ph_close(in);
    return NULL;
}

static int ph_seek(Input *in, int64_t target) {
    in->deadline = api.av_gettime_relative() + 8000000;
    AVStream *v = in->fmt->streams[in->video];
    // Program streams can start a packet between audio frames. Decode some earlier data for synchronization.
    if (!strcmp(in->fmt->iformat->name, "mpeg")) target = target > 750000 ? target - 750000 : 0;
    int64_t ts = api.av_rescale_q(av_sat_add64(target, in->start), AV_TIME_BASE_Q, v->time_base);
    if (v->start_time != AV_NOPTS_VALUE && ts < v->start_time) ts = v->start_time;
    int rc = api.av_seek_frame(in->fmt, in->video, ts, AVSEEK_FLAG_BACKWARD);
    if (rc < 0) rc = api.av_seek_frame(in->fmt, -1, in->start, AVSEEK_FLAG_BACKWARD);
    return rc;
}

static int64_t timestamp(Input *in, int64_t ts, AVRational base) {
    return ts == AV_NOPTS_VALUE ? ts : av_sat_sub64(api.av_rescale_q(ts, base, AV_TIME_BASE_Q), in->start);
}

static int ph_read(Input *in, Encoded *out) {
    AVPacket *p = in->packet;
    in->deadline = api.av_gettime_relative() + 8000000;
    for (;;) {
        api.av_packet_unref(p);
        if (interrupt(in)) return AVERROR_EXIT;
        int rc = api.av_read_frame(in->fmt, p);
        if (rc < 0) return rc == AVERROR_EOF ? 0 : rc;
        if (p->stream_index != in->video && p->stream_index != in->audio) continue;
        if (!p->data || p->size <= 0) continue;
        if (p->size > 64 * 1024 * 1024) return AVERROR_INVALIDDATA;
        AVRational base = in->fmt->streams[p->stream_index]->time_base;
        *out = (Encoded){timestamp(in, p->pts, base), timestamp(in, p->dts, base),
            p->data, p->size, !!(p->flags & AV_PKT_FLAG_KEY), p->stream_index == in->audio};
        return 1;
    }
}

struct Decoder {
    AVCodecContext *ctx;
    AVFrame *frame, *cpu;
    AVPacket *packet;
    struct SwsContext *scale;
    SwrContext *resample;
    int64_t next, step;
    int audio, rate, format, channels, resync;
};

static void ph_free(Decoder *d) {
    if (!d) return;
    api.sws_freeContext(d->scale);
    api.swr_free(&d->resample);
    api.av_packet_free(&d->packet);
    api.av_frame_free(&d->cpu);
    api.av_frame_free(&d->frame);
    api.avcodec_free_context(&d->ctx);
    free(d);
}

static enum AVPixelFormat choose_format(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    for (const enum AVPixelFormat *p = formats; *p != AV_PIX_FMT_NONE; ++p)
        if (*p == AV_PIX_FMT_VAAPI) return *p;
    return api.avcodec_default_get_format(ctx, formats);
}

static Decoder *ph_decoder(Input *in, int audio, int hardware) {
    int index = audio ? in->audio : in->video;
    if (index < 0) return NULL;
    AVStream *stream = in->fmt->streams[index];
    AVCodecParameters *params = stream->codecpar;
    const AVCodec *codec = api.avcodec_find_decoder(params->codec_id);
    if (!codec) return NULL;
    Decoder *d = calloc(1, sizeof(*d));
    if (!d) return NULL;
    d->audio = audio;
    d->ctx = api.avcodec_alloc_context3(codec);
    d->frame = api.av_frame_alloc();
    d->cpu = api.av_frame_alloc();
    d->packet = api.av_packet_alloc();
    if (!d->ctx || !d->frame || !d->cpu || !d->packet) goto fail;
    if (api.avcodec_parameters_to_context(d->ctx, params) < 0) goto fail;
    d->ctx->pkt_timebase = AV_TIME_BASE_Q;
    d->ctx->thread_count = audio ? 1 : 2;
    d->ctx->max_pixels = 33554432;
    AVRational fps = stream->avg_frame_rate;
    d->step = fps.num > 0 && fps.den > 0 ? api.av_rescale_q(1, av_inv_q(fps), AV_TIME_BASE_Q) : 40000;
    if (hardware) {
        for (int i = 0; ; ++i) {
            const AVCodecHWConfig *cfg = api.avcodec_get_hw_config(codec, i);
            if (!cfg) break;
            if (cfg->device_type != AV_HWDEVICE_TYPE_VAAPI || !(cfg->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX)) continue;
            if (api.av_hwdevice_ctx_create(&d->ctx->hw_device_ctx, AV_HWDEVICE_TYPE_VAAPI, NULL, NULL, 0) == 0)
                d->ctx->get_format = choose_format;
            break;
        }
    }
    if (api.avcodec_open2(d->ctx, codec, NULL) < 0) goto fail;
    return d;
fail:
    ph_free(d);
    return NULL;
}

static void ph_flush(Decoder *d) {
    api.avcodec_flush_buffers(d->ctx);
    api.swr_free(&d->resample);
    d->next = 0;
    d->resync = d->audio ? 16 : 0;
}

// Allow a limited number of incomplete packets after a seek. Report persistent errors to Alhazen.
static int decode_result(Decoder *d, int rc) {
    if (rc == AVERROR_INVALIDDATA && d->resync > 0) {
        d->resync--;
        return 0;
    }
    return rc;
}

static int ph_send(Decoder *d, const uint8_t *data, int size, int key, int64_t pts, int64_t dts) {
    if (!data) return api.avcodec_send_packet(d->ctx, NULL);
    AVPacket *p = d->packet;
    api.av_packet_unref(p);
    int rc = api.av_new_packet(p, size);
    if (rc < 0) return rc;
    memcpy(p->data, data, size);
    p->pts = pts;
    p->dts = dts;
    if (key) p->flags |= AV_PKT_FLAG_KEY;
    return decode_result(d, api.avcodec_send_packet(d->ctx, p));
}

static int ph_receive(Decoder *d, Picture *out) {
    AVFrame *f = d->frame;
    api.av_frame_unref(d->cpu);
    int rc = api.avcodec_receive_frame(d->ctx, f);
    if (rc == AVERROR(EAGAIN) || rc == AVERROR_EOF) return 0;
    if (rc < 0) return decode_result(d, rc);
    d->resync = 0;
    out->pts = f->best_effort_timestamp == AV_NOPTS_VALUE ? d->next : f->best_effort_timestamp;
    if (d->audio) {
        if (f->sample_rate <= 0 || f->nb_samples <= 0 || f->nb_samples > 1048576) return AVERROR_INVALIDDATA;
        out->rate = f->sample_rate;
        out->samples = f->nb_samples;
        d->step = (int64_t)f->nb_samples * AV_TIME_BASE / f->sample_rate;
    } else {
        if (f->width <= 0 || f->height <= 0 || (int64_t)f->width * f->height > 33554432) return AVERROR_INVALIDDATA;
        out->width = f->width;
        out->height = f->height;
        out->hardware = f->format == AV_PIX_FMT_VAAPI;
        if (out->hardware && (rc = api.av_hwframe_transfer_data(d->cpu, f, 0)) < 0) return rc;
    }
    d->next = av_sat_add64(out->pts, d->step);
    return 1;
}

static int ph_bgra(Decoder *d, uint8_t *data, int width, int height) {
    AVFrame *f = d->frame->format == AV_PIX_FMT_VAAPI ? d->cpu : d->frame;
    d->scale = api.sws_getCachedContext(d->scale, f->width, f->height, f->format,
        width, height, AV_PIX_FMT_BGRA, SWS_BILINEAR, NULL, NULL, NULL);
    if (!d->scale) return AVERROR_INVALIDDATA;
    uint8_t *dst[4] = {data};
    int strides[4] = {width * 4};
    return api.sws_scale(d->scale, (const uint8_t *const *)f->data, f->linesize, 0, f->height, dst, strides);
}

static int ph_audio(Decoder *d, float *data) {
    AVFrame *f = d->frame;
    if (!d->resample || d->rate != f->sample_rate || d->format != f->format || d->channels != f->ch_layout.nb_channels) {
        api.swr_free(&d->resample);
        AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
        d->rate = f->sample_rate;
        d->format = f->format;
        d->channels = f->ch_layout.nb_channels;
        int rc = api.swr_alloc_set_opts2(&d->resample, &stereo, AV_SAMPLE_FMT_FLT, d->rate,
            &f->ch_layout, f->format, d->rate, 0, NULL);
        if (rc < 0) return rc;
        if ((rc = api.swr_init(d->resample)) < 0) {
            api.swr_free(&d->resample);
            return rc;
        }
    }
    uint8_t *dst = (uint8_t *)data;
    return api.swr_convert(d->resample, &dst, f->nb_samples, (const uint8_t **)f->extended_data, f->nb_samples);
}

const Adapter PH_ADAPTER = {
    LIBAVFORMAT_VERSION_MAJOR, ph_load, ph_open, ph_close, ph_seek, ph_read,
    ph_decoder, ph_free, ph_flush, ph_send, ph_receive, ph_bgra, ph_audio
};
