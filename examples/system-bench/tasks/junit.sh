export JAVA_TOOL_OPTIONS="-XX:ActiveProcessorCount=2 -Xmx512m"
case "$1" in
    build)
        mkdir classes
        find src/main/java -name '*.java' > sources
        javac --release 8 -encoding UTF-8 -cp lib/hamcrest-core-1.3.jar -d classes @sources
        javac --release 8 -encoding UTF-8 -cp classes:lib/hamcrest-core-1.3.jar \
            -d classes -sourcepath src/test/java src/test/java/junit/tests/framework/AllTests.java
        ;;
    test) java -cp classes:lib/hamcrest-core-1.3.jar org.junit.runner.JUnitCore junit.tests.framework.AllTests ;;
esac
