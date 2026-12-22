case "$1" in
    build)
        cmake -S . -B build -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
            -DENABLE_CJSON_TEST=ON -DENABLE_CJSON_UTILS=ON -DENABLE_CUSTOM_COMPILER_FLAGS=OFF
        cmake --build build -j2
        ;;
    test) ctest --test-dir build --no-tests=error --output-on-failure ;;
esac
