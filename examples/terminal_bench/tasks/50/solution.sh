#!/usr/bin/env bash
set -euo pipefail
umask 077
mkdir /app/ssl
cd /app/ssl
openssl genrsa -out server.key 2048
openssl req -new -x509 -key server.key -sha256 -days 365 \
    -subj '/O=DevOps Team/CN=dev-internal.company.local' -out server.crt
cat server.key server.crt > server.pem
openssl x509 -in server.crt -noout -subject -dates -fingerprint -sha256 > verification.txt

cat > /app/check_cert.py <<'PY'
from datetime import datetime
from pathlib import Path
import subprocess

cert = Path("/app/ssl/server.crt")
if not cert.is_file():
    raise SystemExit("Missing server certificate")
subprocess.run(["openssl", "verify", "-check_ss_sig", "-CAfile", cert, cert], check=True)
details = subprocess.check_output(
    ["openssl", "x509", "-in", cert, "-noout", "-nameopt", "RFC2253",
     "-subject", "-issuer", "-enddate"], text=True
)
fields = dict(line.split("=", 1) for line in details.splitlines())
subject = fields["subject"]
if subject != "CN=dev-internal.company.local,O=DevOps Team" or fields["issuer"] != subject:
    raise SystemExit("Unexpected certificate identity")
end = datetime.strptime(fields["notAfter"], "%b %d %H:%M:%S %Y %Z")
print("Common Name:", subject.split(",")[0].removeprefix("CN="))
print("Expiration Date:", end.date())
print("Certificate verification successful")
PY
python3 /app/check_cert.py
key_mode=$(stat -c %a server.key)
pem_mode=$(stat -c %a server.pem)
[[ $key_mode == 600 && $pem_mode == 600 ]]
cat server.key server.crt | cmp - server.pem
openssl rsa -in server.key -check -noout
public_key=$(openssl pkey -in server.key -pubout)
cert_key=$(openssl x509 -in server.crt -noout -pubkey)
[[ $public_key == "$cert_key" ]]
openssl x509 -in server.crt -noout -subject -dates -fingerprint -sha256 | cmp - verification.txt
start=$(openssl x509 -in server.crt -noout -startdate)
end=$(openssl x509 -in server.crt -noout -enddate)
start_seconds=$(date -d "${start#*=}" +%s)
end_seconds=$(date -d "${end#*=}" +%s)
seconds=$((end_seconds - start_seconds))
(( seconds == 365 * 86400 ))
attributes=$(openssl x509 -in server.crt -noout -text | grep -E 'Public Key Algorithm:|Public-Key:|Signature Algorithm:')
[[ $attributes == *'Public Key Algorithm: rsaEncryption'* ]]
[[ $attributes == *'Public-Key: (2048 bit)'* ]]
[[ $attributes == *'Signature Algorithm: sha256WithRSAEncryption'* ]]
{
    openssl x509 -in server.crt -noout -subject -issuer -nameopt RFC2253
    printf '%s\nkey_mode=%s\npem_mode=%s\nvalidity_seconds=%d\n' \
        "$attributes" "$key_mode" "$pem_mode" "$seconds"
} > /tmp/certificate.txt

python3 -I -m pytest -v -p no:cacheprovider --tb=no /inputs/test_outputs.py
