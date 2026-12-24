export GOMAXPROCS=2 GOPROXY=off GOTOOLCHAIN=local GOTELEMETRY=off
case "$1" in
    build)
        go build -p 2 .
        go test -p 2 -c -o xxhash.test .
        ;;
    test) ./xxhash.test -test.v ;;
esac
