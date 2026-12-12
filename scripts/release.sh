#!/usr/bin/env bash
#
# release.sh
# Update version across all manifests.
#
# Usage: bash scripts/release.sh <version> [--dry-run] [--help]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
GUI_DIR="${REPO_ROOT}/etlp-gui"
DRY_RUN=false
VERSION=""

C_GREEN='\033[1;32m'
C_YELLOW='\033[1;33m'
C_RED='\033[1;31m'
C_CYAN='\033[1;36m'
C_RESET='\033[0m'

_log()     { printf "${C_GREEN}%12s${C_RESET} %s\n" "$1" "$2"; }
_log_err() { printf "${C_RED}%12s${C_RESET} %s\n" "error" "$1" >&2; }

_on_exit() {
    local code=$?
    if [ "${code}" -ne 0 ]; then
        printf "${C_RED}%12s${C_RESET} exited with code %s\n" "error" "${code}" >&2
    fi
}
trap _on_exit EXIT

show_help() {
    cat <<'EOF'
release.sh — Update version across all manifests

USAGE
    bash scripts/release.sh <version> [OPTIONS]

ARGUMENTS
    <version>    New version, e.g. v0.0.2 or 0.0.2

OPTIONS
    --dry-run    Print actions without making changes
    --help, -h   Show this message

WHAT IT DOES
    Updates version in:
         Cargo.toml (workspace)
         etlp-gui/src-tauri/Cargo.toml
         etlp-gui/src-tauri/tauri.conf.json
         etlp-gui/package.json
    Does not run compilation checks or perform any git operations.
EOF
}

_validate_version() {
    local v="${1#v}"
    if ! printf '%s' "${v}" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+$'; then
        _log_err "invalid version '${1}' — expected vX.Y.Z or X.Y.Z"
        exit 1
    fi
    printf '%s' "${v}"
}

_bump_cargo_toml() {
    local file="$1" ver="$2"
    _log "Bumping" "${file#"${REPO_ROOT}/"} → ${ver}"
    if ! "${DRY_RUN}"; then
        sed -i '' "s/^version = \"[^\"]*\"/version = \"${ver}\"/" "${file}"
    fi
}

_bump_json_version() {
    local file="$1" ver="$2"
    _log "Bumping" "${file#"${REPO_ROOT}/"} → ${ver}"
    if ! "${DRY_RUN}"; then
        # Match top-level "version" field (2-space indent) in JSON manifests
        sed -i '' "s/^  \"version\": \"[^\"]*\"/  \"version\": \"${ver}\"/" "${file}"
    fi
}

bump_versions() {
    local ver="$1"
    _bump_cargo_toml "${REPO_ROOT}/Cargo.toml"                        "${ver}"
    _bump_cargo_toml "${GUI_DIR}/src-tauri/Cargo.toml"                "${ver}"
    _bump_json_version "${GUI_DIR}/src-tauri/tauri.conf.json"         "${ver}"
    _bump_json_version "${GUI_DIR}/package.json"                      "${ver}"
}

main() {
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --dry-run)  DRY_RUN=true ;;
            --help|-h)  show_help; exit 0 ;;
            -*)         _log_err "unknown option: $1"; show_help; exit 1 ;;
            *)          VERSION="$1" ;;
        esac
        shift
    done

    if [[ -z "${VERSION}" ]]; then
        _log_err "version argument is required"
        printf "\n"
        show_help
        exit 1
    fi

    local ver
    ver="$(_validate_version "${VERSION}")"

    printf "${C_CYAN}%12s${C_RESET} %s\n" "Version" "${ver}"

    if "${DRY_RUN}"; then
        printf "${C_YELLOW}%12s${C_RESET} no changes will be made\n" "dry-run"
    fi

    bump_versions "${ver}"

    printf "${C_GREEN}%12s${C_RESET} version update to %s complete\n" "Finished" "${ver}"
}

main "$@"
