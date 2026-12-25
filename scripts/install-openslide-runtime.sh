#!/usr/bin/env bash
set -euo pipefail

readonly OPENSLIDE_VERSION="4.0.1"
readonly OPENSLIDE_BIN_VERSION="4.0.1.2"

runtime_dir="${RUNNER_TEMP:?RUNNER_TEMP is required}/openslide-runtime"
env_file="${GITHUB_ENV:?GITHUB_ENV is required}"
library="${runtime_dir}/openslide_bin/libopenslide.so.1"

python3 -m pip install --only-binary=:all: --no-deps \
  --target "${runtime_dir}" "openslide-bin==${OPENSLIDE_BIN_VERSION}"

if [[ ! -f "${library}" ]]; then
  printf 'openslide-bin %s did not provide %s\n' "${OPENSLIDE_BIN_VERSION}" "${library}" >&2
  exit 1
fi

python3 - "${library}" "${OPENSLIDE_VERSION}" <<'PY'
import ctypes
import sys

library, expected = sys.argv[1:]
oracle = ctypes.CDLL(library)
oracle.openslide_get_version.restype = ctypes.c_char_p
version = oracle.openslide_get_version().decode()
if version != expected:
    raise SystemExit(f"expected OpenSlide {expected}, got {version}")
print(f"Using OpenSlide {version}: {library}")
PY

printf 'OPENSLIDE_LIB_PATH=%s\n' "${library}" >> "${env_file}"
