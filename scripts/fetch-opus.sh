#!/usr/bin/env bash
set -euo pipefail

VERSION="1.5.2"
EXPECTED_SHA256="65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
THIRD_PARTY="${REPO_ROOT}/third_party"
TARBALL="${THIRD_PARTY}/opus-${VERSION}.tar.gz"
TARGET_DIR="${THIRD_PARTY}/opus-${VERSION}"
URL="https://downloads.xiph.org/releases/opus/opus-${VERSION}.tar.gz"

if [[ -f "${TARGET_DIR}/CMakeLists.txt" ]]; then
  echo "libopus ${VERSION} already present at ${TARGET_DIR}"
  exit 0
fi

mkdir -p "${THIRD_PARTY}"
echo "Downloading ${URL} ..."
curl -fsSL -o "${TARBALL}" "${URL}"

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_SHA256="$(sha256sum "${TARBALL}" | awk '{print $1}')"
else
  ACTUAL_SHA256="$(shasum -a 256 "${TARBALL}" | awk '{print $1}')"
fi

if [[ "${ACTUAL_SHA256}" != "${EXPECTED_SHA256}" ]]; then
  rm -f "${TARBALL}"
  echo "ERROR: SHA-256 mismatch! Expected ${EXPECTED_SHA256}, got ${ACTUAL_SHA256}" >&2
  exit 1
fi

echo "SHA-256 verified. Extracting..."
tar -xzf "${TARBALL}" -C "${THIRD_PARTY}"
rm -f "${TARBALL}"
echo "Done: ${TARGET_DIR}"
