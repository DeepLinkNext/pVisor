#!/bin/bash
set -euo pipefail
cd /app
cat > mystery.c <<'C'
#include <math.h>
#include <stdio.h>

typedef struct { float x, y, z; } Vec;

static float dot(Vec a, Vec b) {
    return a.x*b.x + a.y*b.y + a.z*b.z;
}

static Vec unit(Vec a) {
    float len = sqrtf(dot(a,a));
    return (Vec){a.x/len, a.y/len, a.z/len};
}

// Project the sphere center onto the ray, then subtract half the chord.
static float sphere(Vec p, Vec d) {
    Vec offset = {-p.x, -.5f-p.y, -5-p.z};
    float along = dot(offset,d);
    float chord2 = 1 - dot(offset,offset) + along*along;
    if (chord2 <= 0) return INFINITY;
    float t = along - sqrtf(chord2);
    return t > .001f ? t : INFINITY;
}

static Vec shade(Vec ray) {
    Vec sun = unit((Vec){1,1,-1});
    float t = sphere((Vec){0}, ray);
    if (isfinite(t)) {
        Vec n = unit((Vec){ray.x*t, ray.y*t+.5f, ray.z*t+5});
        float red = .2f + .8f*fmaxf(0, dot(n,sun));
        return (Vec){red, red*.2f, red*.2f};
    }
    if (ray.y < 0) {
        float distance = -1.5f/ray.y;
        Vec p = {distance*ray.x, -1.499f, distance*ray.z};
        int tile = (int)floorf(p.x) + (int)floorf(p.z);
        float light = isfinite(sphere(p,sun)) ? 0 : sun.y;
        float gray = (tile%2 ? .4f : .9f) * (.2f + .8f*light);
        return (Vec){gray, gray, gray};
    }
    float sky = (ray.y+1)*.5f;
    return (Vec){1-.5f*sky, 1-.3f*sky, 1};
}

int main(void) {
    FILE *out = fopen("image.ppm", "w");
    if (!out) return 1;
    fputs("P3\n800 600\n255\n", out);
    for (int row = 0; row < 600; ++row) {
        float y = 2*(1-row/599.f)-1;
        for (int col = 0; col < 800; ++col) {
            float x = (8.f/3)*(col/799.f) - 4.f/3;
            Vec c = shade(unit((Vec){x,y,-1}));
            fprintf(out, "%d %d %d\n", (int)(255.99f*c.x),
                    (int)(255.99f*c.y), (int)(255.99f*c.z));
        }
    }
    return fclose(out) != 0;
}
C

bytes=$(gzip -c < mystery.c | wc -c)
echo "mystery.c gzip: $bytes bytes"
test "$bytes" -lt 2000
/opt/check/bin/python -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
