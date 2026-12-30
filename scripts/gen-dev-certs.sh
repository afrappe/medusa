#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_DIR="${1:-${REPO_ROOT}/.dev-certs}"
DAYS="${CERT_DAYS:-365}"

mkdir -p "${OUT_DIR}"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

cat > "${TMP_DIR}/server.ext" <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid,issuer
EOF

cat > "${TMP_DIR}/agent-01.ext" <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=clientAuth
subjectAltName=DNS:agent-01
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid,issuer
EOF

# 1. Local Root CA
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out "${OUT_DIR}/ca.key" 2>/dev/null
openssl req -x509 -new -nodes -key "${OUT_DIR}/ca.key" -sha256 -days "${DAYS}" \
    -subj "/CN=medusa-dev-ca" \
    -addext "basicConstraints=critical,CA:TRUE,pathlen:0" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -addext "subjectKeyIdentifier=hash" \
    -out "${OUT_DIR}/ca.crt"

# 2. Core Server certificate (SAN: DNS:localhost, IP:127.0.0.1)
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out "${OUT_DIR}/server.key" 2>/dev/null
openssl req -new -key "${OUT_DIR}/server.key" \
    -subj "/CN=localhost" \
    -out "${TMP_DIR}/server.csr"
openssl x509 -req -in "${TMP_DIR}/server.csr" \
    -CA "${OUT_DIR}/ca.crt" -CAkey "${OUT_DIR}/ca.key" -CAcreateserial \
    -CAserial "${TMP_DIR}/ca.srl" \
    -out "${OUT_DIR}/server.crt" -days "${DAYS}" -sha256 \
    -extfile "${TMP_DIR}/server.ext" 2>/dev/null

# 3. Edge Agent client certificate (SAN: DNS:agent-01)
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out "${OUT_DIR}/agent-01.key" 2>/dev/null
openssl req -new -key "${OUT_DIR}/agent-01.key" \
    -subj "/CN=agent-01" \
    -out "${TMP_DIR}/agent-01.csr"
openssl x509 -req -in "${TMP_DIR}/agent-01.csr" \
    -CA "${OUT_DIR}/ca.crt" -CAkey "${OUT_DIR}/ca.key" -CAserial "${TMP_DIR}/ca.srl" \
    -out "${OUT_DIR}/agent-01.crt" -days "${DAYS}" -sha256 \
    -extfile "${TMP_DIR}/agent-01.ext" 2>/dev/null

chmod 600 "${OUT_DIR}/ca.key" "${OUT_DIR}/server.key" "${OUT_DIR}/agent-01.key"
chmod 644 "${OUT_DIR}/ca.crt" "${OUT_DIR}/server.crt" "${OUT_DIR}/agent-01.crt"

echo "Generated development mTLS certificates in ${OUT_DIR}"
