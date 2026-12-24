#pragma once
#include <stdint.h>

// Only the selected adapter can access FFmpeg structures.
typedef struct Input Input;
typedef struct Decoder Decoder;
typedef struct {
    int64_t duration;
    int width, height, rate, seekable;
} Info;
typedef struct {
    int64_t pts, dts;
    const uint8_t *data;
    int size, key, audio;
} Encoded;
typedef struct {
    int64_t pts;
    int width, height, samples, rate, hardware;
} Picture;
typedef int (*Cancel)(const void *);

typedef struct {
    int major;
    const char *(*load)(void);
    Input *(*open)(const char *, const char *, int, Info *, Cancel, const void *);
    void (*close)(Input *);
    int (*seek)(Input *, int64_t);
    int (*read)(Input *, Encoded *);
    Decoder *(*decoder)(Input *, int, int);
    void (*free)(Decoder *);
    void (*flush)(Decoder *);
    int (*send)(Decoder *, const uint8_t *, int, int, int64_t, int64_t);
    int (*receive)(Decoder *, Picture *);
    int (*bgra)(Decoder *, uint8_t *, int, int);
    int (*audio)(Decoder *, float *);
} Adapter;
