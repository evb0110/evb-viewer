#!/bin/bash
# A certificate authority that lives only on this disposable machine. tls.sh DIR
set -euo pipefail
mkdir -p "$1"; cd "$1"; umask 077
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=EVB drill, this runner only" -keyout ca.key -out ca.pem -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=evb-viewer.com" -keyout leaf.key -out leaf.csr 2>/dev/null
printf 'subjectAltName=DNS:evb-viewer.com,DNS:github.com,DNS:vps-420c0bae.vps.ovh.net\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n' > ext
openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 2 -extfile ext -out leaf.pem 2>/dev/null
rm ca.key leaf.csr ext
