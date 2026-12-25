#!/bin/bash
# A certificate authority that lives only on this disposable machine. tls.sh DIR
set -euo pipefail
mkdir -p "$1"; cd "$1"; umask 077
cat > cnf <<'C'
[req]
distinguished_name=dn
prompt=no
[dn]
CN=EVB drill, this runner only
[ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
subjectKeyIdentifier=hash
[leaf]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:evb-viewer.com,DNS:github.com,DNS:vps-420c0bae.vps.ovh.net
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
C
openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 2 -config cnf -extensions ca -keyout ca.key -out ca.pem 2>/dev/null
openssl req -newkey rsa:2048 -nodes -config cnf -subj "/CN=evb-viewer.com" -keyout leaf.key -out leaf.csr 2>/dev/null
openssl x509 -req -sha256 -in leaf.csr -CA ca.pem -CAkey ca.key -set_serial "0x$(openssl rand -hex 8)" -days 2 -extfile cnf -extensions leaf -out leaf.pem 2>/dev/null
rm ca.key leaf.csr cnf
openssl verify -CAfile ca.pem leaf.pem
