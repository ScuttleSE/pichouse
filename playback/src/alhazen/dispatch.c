#include "adapter.h"
#include <stdio.h>

extern const Adapter system_adapter, ffmpeg8, ffmpeg9;
static const Adapter *const candidates[] = {
#ifdef PH_MULTI
    &ffmpeg9, &ffmpeg8,
#endif
    &system_adapter,
};
static const Adapter *active;

// Rust OnceLock publishes the selected adapter to all workers.
const char *ph_load(void) {
    static char errors[512];
    size_t used = 0;
    for (size_t i = 0; i < sizeof candidates / sizeof *candidates; ++i) {
        const Adapter *candidate = candidates[i];
        const char *missing = candidate->load();
        if (!missing) {
            active = candidate;
            return NULL;
        }
        int n = snprintf(errors + used, sizeof errors - used, "%slibavformat %d: %s",
                         i ? ", " : "", candidate->major, missing);
        if (n > 0 && (size_t)n < sizeof errors - used) used += n;
    }
    return errors;
}

int ph_major(void) { return active->major; }
Input *ph_open(const char *path, const char *formats, int audio, Info *info, Cancel cancel, const void *token) {
    return active->open(path, formats, audio, info, cancel, token);
}
void ph_close(Input *in) { active->close(in); }
int ph_seek(Input *in, int64_t target) { return active->seek(in, target); }
int ph_read(Input *in, Encoded *out) { return active->read(in, out); }
Decoder *ph_decoder(Input *in, int audio, int hw) { return active->decoder(in, audio, hw); }
void ph_free(Decoder *d) { active->free(d); }
void ph_flush(Decoder *d) { active->flush(d); }
int ph_send(Decoder *d, const uint8_t *data, int size, int key, int64_t pts, int64_t dts) {
    return active->send(d, data, size, key, pts, dts);
}
int ph_receive(Decoder *d, Picture *out) { return active->receive(d, out); }
int ph_bgra(Decoder *d, uint8_t *data, int w, int h) { return active->bgra(d, data, w, h); }
int ph_audio(Decoder *d, float *data) { return active->audio(d, data); }
