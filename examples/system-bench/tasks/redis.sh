case "$1" in
    build)
        make -C src -j2 MALLOC=libc OPTIMIZATION=-O0 REDIS_CFLAGS=-DREDIS_TEST redis-server
        ;;
    test) src/redis-server test all ;;
esac
