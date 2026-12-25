RUN apt-get -o Acquire::Retries=3 update && DEBIAN_FRONTEND=noninteractive apt-get -o Acquire::Retries=3 install -y --no-install-recommends \
    ca-certificates curl clang r-base-dev python3-pytest r-cran-inline r-cran-gridextra \
    r-cran-rcpp r-cran-rcppeigen r-cran-loo r-cran-pkgbuild r-cran-quickjsr r-cran-ggplot2 \
    && rm -rf /var/lib/apt/lists/*
RUN set -eu; \
    mkdir -p /root/.R; \
    printf '%s\n' 'CXX17 = clang++' 'CXX17FLAGS = -O1 -g0 -ffp-contract=off' > /root/.R/Makevars; \
    cd /tmp; \
    install_cran() { \
        curl -fsSL --retry 3 "https://cran.r-project.org/src/contrib/Archive/${1%_*}/$1.tar.gz" -o "$1.tar.gz"; \
        echo "$2  $1.tar.gz" | sha256sum -c -; \
        R CMD INSTALL "$1.tar.gz"; \
        rm "$1.tar.gz"; \
    }; \
    install_cran BH_1.84.0-0 6fb660755f572cd975073d7052075654acf8db12d208954ca223b8e4f77ef1ac; \
    install_cran RcppParallel_5.1.10 eb257004ce2390f8e7f75d6cdd86466971bb24f9a20ccc5b0689bb7ce392f34d; \
    install_cran StanHeaders_2.32.10 c3125b8d7dc4c6b7082258b2fa6c9530c2e4714c89ffd08b8e72f4c9f4108582; \
    install_cran rstan_2.32.7 5931cf77fb01672f962c203c49bb4508f86f55553cac97f58ff0c7a55b72174a; \
    Rscript -e 'library(rstan); stopifnot(packageVersion("rstan") == "2.32.7")'
