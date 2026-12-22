case "$1" in
    build)
        ./configure --disable-shared
        make -j2 sqlite3 testfixture
        ;;
    test)
        for t in select1 trans lock; do
            ./testfixture "test/$t.test"
        done
        ;;
esac
