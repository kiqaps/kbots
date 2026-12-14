#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF' >&2
Usage: scripts/bump-version.sh [--print-next] <patch|minor|major|X.Y.Z>

Bumps the workspace version across Cargo.toml, Cargo.lock, web/package.json,
web/openapi.json, and web/src/api/schema.d.ts.

Options:
  --print-next  Compute and print the next version without modifying files.
EOF
  exit 1
}

PRINT_ONLY=0
if [[ "${1:-}" == "--print-next" ]]; then
  PRINT_ONLY=1
  shift
fi

TARGET="${1:-}"
if [[ -z "$TARGET" || $# -ne 1 ]]; then
  usage
fi

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

CURRENT_VERSION="$(awk '
  /^\[workspace\.package\]/ { in_section = 1; next }
  /^\[/ { in_section = 0 }
  in_section && /^version[[:space:]]*=/ {
    gsub(/^version[[:space:]]*=[[:space:]]*"|".*$/, "")
    print
    exit
  }
' Cargo.toml)"

if [[ ! "$CURRENT_VERSION" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
  echo "error: could not parse current workspace version from Cargo.toml (got '${CURRENT_VERSION}')" >&2
  exit 1
fi

MAJOR="${BASH_REMATCH[1]}"
MINOR="${BASH_REMATCH[2]}"
PATCH="${BASH_REMATCH[3]}"

case "$TARGET" in
  patch)
    NEW_VERSION="${MAJOR}.${MINOR}.$((PATCH + 1))"
    ;;
  minor)
    NEW_VERSION="${MAJOR}.$((MINOR + 1)).0"
    ;;
  major)
    NEW_VERSION="$((MAJOR + 1)).0.0"
    ;;
  *)
    CLEAN="${TARGET#v}"
    CLEAN="${CLEAN#V}"
    if [[ ! "$CLEAN" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
      echo "error: invalid version or bump type '${TARGET}' (expected patch, minor, major, or X.Y.Z)" >&2
      exit 1
    fi
    NEW_VERSION="$CLEAN"
    ;;
esac

if [[ "$NEW_VERSION" == "$CURRENT_VERSION" ]]; then
  echo "error: new version (${NEW_VERSION}) is identical to current version (${CURRENT_VERSION})" >&2
  exit 1
fi

if [[ "$PRINT_ONLY" -eq 1 ]]; then
  printf '%s\n' "$NEW_VERSION"
  exit 0
fi

echo "Bumping kbots version: ${CURRENT_VERSION} -> ${NEW_VERSION}" >&2

# 1. Update [workspace.package] version in Cargo.toml
awk -v new_ver="$NEW_VERSION" '
  /^\[workspace\.package\]/ { in_section = 1 }
  /^\[/ && !/^\[workspace\.package\]/ { in_section = 0 }
  in_section && !updated && /^version[[:space:]]*=/ {
    print "version = \"" new_ver "\""
    updated = 1
    next
  }
  { print }
  END {
    if (!updated) {
      print "error: failed to update version in Cargo.toml" > "/dev/stderr"
      exit 1
    }
  }
' Cargo.toml > Cargo.toml.tmp
mv Cargo.toml.tmp Cargo.toml

# 2. Update version in web/package.json
node -e '
  const fs = require("fs");
  const path = "web/package.json";
  const pkg = JSON.parse(fs.readFileSync(path, "utf8"));
  pkg.version = process.argv[1];
  fs.writeFileSync(path, JSON.stringify(pkg, null, 2) + "\n");
' "$NEW_VERSION"

# 3. Sync Cargo.lock workspace entries without changing external dependencies
cargo update --workspace --offline >&2

# 4. Regenerate OpenAPI schema and TypeScript API types
cargo run -p kbots-cli -- openapi > web/openapi.json
pnpm --dir web api:gen >&2

printf '%s\n' "$NEW_VERSION"
