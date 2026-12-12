#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p "${ROOT}/dist"
go install github.com/akavel/rsrc@v0.10.2
cd "${ROOT}/utils/launcher"
"$(go env GOPATH)/bin/rsrc" -ico \
  "${ROOT}/etlp-gui/src-tauri/icons/icon.ico" -o rsrc.syso
GOOS=windows GOARCH=amd64 GO111MODULE=off go build -trimpath \
  -ldflags "-H windowsgui -s -w" -o "${ROOT}/dist/Player.exe" .
