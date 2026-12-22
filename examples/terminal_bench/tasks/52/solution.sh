#!/bin/bash
set -euo pipefail
cd /app
cat > image.c <<'SOURCE'
#include <math.h>
#include <stdio.h>

typedef struct { double r, g, b; } Color;

static Color shade(double x, double y) {
    // Camera ray t*(x,y,-1), unit sphere centered at (0,-.5,-5).
    double a = x*x + y*y + 1;
    double projection = 5 - .5*y;
    double discriminant = projection*projection - 24.25*a;
    const double sun = 1 / sqrt(3);
    if (discriminant >= 0) {
        // The ground is tangent below the sphere, so the near root wins.
        double t = (projection - sqrt(discriminant)) / a;
        double diffuse = (t*x + t*y + .5 - (5-t)) * sun;
        double red = .2 + .8*fmax(0, diffuse);
        return (Color){red, red*.2, red*.2};
    }
    if (y >= 0) {
        double blend = .5 + .5*y/sqrt(a);
        return (Color){1 - .5*blend, 1 - .3*blend, 1};
    }

    double depth = -1.5/y;
    double px = depth*x, pz = -depth;
    int tile = (int)(floor(px) + floor(pz));
    // Distance from sphere center to the half-line toward the sun.
    double dx = -px, dy = .999, dz = -5 - pz;
    double along = (dx + dy - dz)*sun;
    int shadow = along > 0 && dx*dx + dy*dy + dz*dz - along*along <= 1;
    double gray = (tile % 2 ? .4 : .9) * (shadow ? .2 : .2 + .8*sun);
    return (Color){gray, gray, gray};
}

int main(void) {
    enum { W = 2400, H = 1800 };
    FILE *out = fopen("reconstructed.ppm", "wb");
    if (!out) return 1;
    fprintf(out, "P6\n%d %d\n255\n", W, H);
    for (int j = 0; j < H; ++j) {
        double y = 1 - 2.0*j/(H-1);
        for (int i = 0; i < W; ++i) {
            double x = (2.0*i/(W-1) - 1)*W/H;
            Color c = shade(x, y);
            putc(255.99*c.r, out);
            putc(255.99*c.g, out);
            putc(255.99*c.b, out);
        }
    }
    return ferror(out) || fclose(out);
}
SOURCE

bytes=$(gzip < image.c | wc -c)
test "$bytes" -lt 2000
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
cp /jail/reconstructed.ppm /app/reconstructed.ppm
