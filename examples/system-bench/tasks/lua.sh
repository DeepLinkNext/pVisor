case "$1" in
    build) make -j2 linux ;;
    test)
        export PATH="$PWD/src:$PATH"
        cd ../lua-5.4.8-tests
        lua -e '_U=true' all.lua
        ;;
esac
