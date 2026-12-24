case "$1" in
    build)
        cmake -S . -B build -DFMT_DOC=OFF -DFMT_TEST=ON -DCMAKE_POLICY_VERSION_MINIMUM=3.5
        cmake --build build -j2 --target base-test format-test ranges-test
        ;;
    test) ctest --test-dir build --no-tests=error --output-on-failure -R '^(base|format|ranges)-test$' ;;
esac
