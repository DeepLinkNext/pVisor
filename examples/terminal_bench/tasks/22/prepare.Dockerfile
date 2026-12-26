RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    git openssh-client openssh-server && rm -rf /var/lib/apt/lists/*

# The replay runs Git through `su - user`, which resets the image environment.
RUN git config --system user.useConfigOnly true && \
    printf '%s\n' \
    'export GIT_AUTHOR_DATE=2025-01-01T00:00:00Z GIT_COMMITTER_DATE=2025-01-01T00:00:00Z' \
    'git() {' \
    '    if [ "${1-}" = push ]; then shift; set -- push --no-progress "$@"; fi' \
    '    command git "$@"' \
    '}' > /etc/profile.d/replay-git.sh
