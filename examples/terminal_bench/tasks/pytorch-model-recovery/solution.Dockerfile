RUN python3 -m pip install --no-cache-dir numpy==2.3.1 pytest==8.4.1
# At terminal-bench-2 69671fba, tests/weights_gtruth.pt and environment/weights.pt share this Git blob.
RUN blob=$({ printf 'blob 5032882\0'; cat /app/weights.pt; } | sha1sum) \
    && test "${blob%% *}" = 715795691d4d1dfeeaa3fe24c1645d62b0347c35 \
    && install -D -m 0444 /app/weights.pt /tests/weights_gtruth.pt
