RUN git clone --bare --single-branch --branch 0.5.3 https://github.com/SPOCKnots/pyknotid.git /opt/pyknotid.git && \
    test "$(git --git-dir=/opt/pyknotid.git rev-parse HEAD)" = 441c807dbec2ee32e1da572e24e58d52a4eb7afa && \
    git config --system url.file:///opt/pyknotid.git.insteadOf https://github.com/SPOCKnots/pyknotid.git
RUN python3 -m pip wheel --wheel-dir /opt/wheels numpy==2.3.0 cython setuptools wheel pkgconfig pytest setuptools_scm scipy networkx planarity peewee vispy sympy appdirs requests tqdm
ENV PIP_NO_INDEX=1 PIP_FIND_LINKS=/opt/wheels
