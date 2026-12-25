#!/bin/bash
set -euo pipefail
umask 077
bash /inputs/guest-replay.sh "$@"

cd /app/ssl
test "$(stat -c %a server.key)" = 600
cmp server.pem <(cat server.key server.crt)
openssl verify -check_ss_sig -CAfile server.crt server.crt
cmp <(openssl pkey -in server.key -pubout) <(openssl x509 -in server.crt -pubkey -noout)
openssl x509 -in server.crt -noout -subject -dates -fingerprint -sha256 | cmp - verification.txt
subject=$(openssl x509 -in server.crt -noout -subject -nameopt RFC2253)
[[ $subject == 'subject=CN=dev-internal.company.local,O=DevOps Team' ]]
start=$(openssl x509 -in server.crt -noout -startdate)
end=$(openssl x509 -in server.crt -noout -enddate)
seconds=$(( $(date -d "${end#*=}" +%s) - $(date -d "${start#*=}" +%s) ))
(( seconds == 365 * 86400 ))
bits=$(openssl x509 -in server.crt -noout -text | grep 'Public-Key:')
[[ $bits == *'Public-Key: (2048 bit)' ]]
printf '%s\n%s\nvalidity_seconds=%d\n' "$subject" "$bits" "$seconds" > /tmp/certificate.txt
