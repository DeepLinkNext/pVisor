case "$1" in
    build)
        rustc --edition=2018 --crate-name itoa --crate-type=rlib src/lib.rs
        rustc --edition=2018 --test tests/test.rs --extern itoa=libitoa.rlib -o itoa-tests
        ;;
    test) ./itoa-tests --test-threads=2 ;;
esac
