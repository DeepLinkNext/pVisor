case "$1" in
    build)
        cmake -S . -B build -DLIBUV_BUILD_TESTS=ON -DLIBUV_BUILD_BENCH=OFF \
            -DCMAKE_POLICY_VERSION_MINIMUM=3.5
        cmake --build build --target uv_run_tests -j2
        ;;
    test)
        export UV_RUN_AS_ROOT=1
        failed=0
        for name in loop_alive timer async thread_create spawn_exit_code spawn_stdout \
                    fs_file_sync fs_file_async fs_event_watch_file tcp_bind_localhost_ok udp_bind; do
            build/uv_run_tests "$name" || failed=1
        done
        exit "$failed"
        ;;
esac
