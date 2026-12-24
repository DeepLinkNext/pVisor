case "$1" in
    build)
        esbuild index.js index.browser.js non-secure/index.js --bundle --platform=node \
            --format=esm --outdir=dist
        cp -r test dist/
        ;;
    test) node --test --test-reporter=tap dist/test/index.test.js dist/test/non-secure.test.js ;;
esac
