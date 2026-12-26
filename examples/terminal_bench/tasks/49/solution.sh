#!/usr/bin/env bash
set -euo pipefail

rm -f /etc/nginx/sites-enabled/default
mkdir -p /var/www/html
echo 'Welcome to the benchmark webserver' > /var/www/html/index.html
echo 'Page not found - Please check your URL' > /var/www/html/404.html

cat > /etc/nginx/nginx.conf <<'NGINX'
user www-data;
worker_processes 1;
pid /run/nginx.pid;
error_log /var/log/nginx/benchmark-error.log;

events {
    worker_connections 1024;
}

http {
    include /etc/nginx/mime.types;
    log_format benchmark '[$time_local] $request_method $request_uri $status "$http_user_agent"';
    access_log /var/log/nginx/benchmark-access.log benchmark;
    limit_req_zone $binary_remote_addr zone=per_ip:10m rate=10r/s;
    include /etc/nginx/conf.d/*.conf;
}
NGINX

cat > /etc/nginx/conf.d/benchmark-site.conf <<'NGINX'
server {
    listen 8080;
    root /var/www/html;
    index index.html;
    limit_req zone=per_ip burst=10;
    error_page 404 /404.html;
    location = /404.html {
        internal;
    }
    location / {
        try_files $uri $uri/ =404;
    }
}
NGINX

nginx -t
cleanup() {
    kill -QUIT "$server"
    wait "$server"
    cat /var/log/nginx/benchmark-error.log >&2
    test ! -s /var/log/nginx/benchmark-error.log
}
nginx -g 'daemon off;' &
server=$!
trap cleanup EXIT

/usr/bin/python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
trap - EXIT
cleanup

# Check each request from the pinned tests after the worker has closed its logs.
/usr/bin/python3 -I - <<'PY'
import re
from datetime import datetime
from pathlib import Path

from requests.utils import default_user_agent

access = Path("/var/log/nginx/benchmark-access.log")
expected = ["/ 200", "/ 200", "/nonexistent-page 404", "/ 200", r"/test-\d+ 404"]
lines = access.read_text().splitlines()
assert len(lines) == len(expected), lines
for line, pattern in zip(lines, expected):
    stamp, fields = line.split("] ", 1)
    datetime.strptime(stamp, "[%d/%b/%Y:%H:%M:%S %z")
    assert re.fullmatch(f'GET {pattern} "{re.escape(default_user_agent())}"', fields), line
print(f"Verified 200 and 404 access log entries: {access}")
PY
