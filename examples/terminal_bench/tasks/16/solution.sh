#!/bin/bash
set -euo pipefail
cd /app/caffe
# Keep the same single-threaded BLAS kernel across guest CPU feature sets.
export OPENBLAS_NUM_THREADS=1 OPENBLAS_CORETYPE=Nehalem
cat > Makefile.config <<'EOF'
CPU_ONLY := 1
USE_OPENCV := 0
USE_LEVELDB := 0
USE_LMDB := 1
BLAS := open
CXXFLAGS := -std=c++14
INCLUDE_DIRS := /usr/include/hdf5/serial
LIBRARY_DIRS := /usr/lib/x86_64-linux-gnu/hdf5/serial
BUILD_DIR := build
Q := @
EOF
# Protobuf 3.21 removed the second (warning threshold) argument.
sed -i 's/SetTotalBytesLimit(kProtoReadBytesLimit, 536870912)/SetTotalBytesLimit(kProtoReadBytesLimit)/' src/caffe/util/io.cpp
# The CIFAR converter stores raw pixels. Only encoded records need OpenCV decoding.
sed -i -e '/^#ifdef USE_OPENCV$/d' -e '/^#else$/,/^#endif  *\/\/ USE_OPENCV$/d' \
    -e '/^  if (DecodeDatumNative/,/^  }$/c\  CHECK(!datum.encoded());' \
    -e 's/^    DecodeDatumNative(.*);/    CHECK(!datum.encoded());/' tools/compute_image_mean.cpp
# Caffe 1.0's individual tool targets compile their objects before building libcaffe.
make -j1 proto
make -j1 .build_release/tools/caffe .build_release/tools/compute_image_mean \
    .build_release/examples/cifar10/convert_cifar_data.bin
sh examples/cifar10/create_cifar10.sh

solver=examples/cifar10/cifar10_quick_solver.prototxt
sed -i -e 's/^max_iter:.*/max_iter: 500/' -e 's/^snapshot:.*/snapshot: 500/' \
    -e 's/^display:.*/display: 25/' -e 's/^solver_mode:.*/solver_mode: CPU/' "$solver"
printf '\nrandom_seed: 42\n' >> "$solver"
build/tools/caffe train --nolog_prefix --solver="$solver" 2>&1 | tee training_output.txt
/usr/bin/python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
