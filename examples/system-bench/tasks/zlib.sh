case "$1" in
    build)
        ./configure
        make -j2
        test -s libz.a && test -x example && test -x examplesh
        ;;
    test) make test ;;
esac
