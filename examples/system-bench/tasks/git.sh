opts=(NO_OPENSSL=1 NO_CURL=1 NO_EXPAT=1 NO_GETTEXT=1 NO_TCLTK=1 CFLAGS=-O0)
case "$1" in
    build) make "${opts[@]}" -j2 git build-unit-tests t/helper/test-tool GIT-BUILD-OPTIONS ;;
    test) make "${opts[@]}" unit-tests ;;
esac
