#!/bin/bash
# Tauri dev uses cargo run on every Rust rebuild. The stable Keychain helper
# checks the caller's signing identity before returning anything to pax.
set -euo pipefail

name="Pax Local Development"
keychain="$HOME/Library/Keychains/login.keychain-db"

local_identity() {
  [[ -f "$keychain" ]] || return 0
  # Self-signed identities are listed without -v. Match the entire name, then
  # use the fingerprint to avoid codesign matching other identities by prefix.
  /usr/bin/security find-identity -p codesigning "$keychain" |
    awk -F '"' -v name="$name" '$2 == name { split($1, fields, " "); print fields[2] }' |
    sort -u
}

sign_dev_binary() {
  /usr/bin/codesign --force --sign "$identity" --keychain "$keychain" \
    --identifier "$2" --options runtime --timestamp=none "$1"
  /usr/bin/codesign --verify --strict "$1"
}

prepare_dev_keychain() {
  local source helper requirement
  source="$(dirname "$0")/macos-dev-keychain.m"
  helper="$(dirname "$1")/pax-dev-keychain"
  requirement="identifier \"com.carter.pax.dev.keychain\" and certificate leaf = H\"$identity\""
  if [[ ! -x "$helper" || "$source" -nt "$helper" ]] ||
     ! /usr/bin/codesign --verify --strict -R "=$requirement" "$helper" 2>/dev/null; then
    signed=$(mktemp "$helper.signed.XXXXXXXX")
    trap 'rm -f "$signed"' EXIT
    /usr/bin/xcrun clang -Os -fobjc-arc -Wno-deprecated-declarations \
      "-DPAX_DEV_CERT=\"$identity\"" "$source" -framework Foundation -framework Security -lbsm -o "$signed"
    sign_dev_binary "$signed" com.carter.pax.dev.keychain
    mv -f "$signed" "$helper"
    trap - EXIT
  fi
  # The app checks the exact executable the runner prepared before each use.
  PAX_DEV_KEYCHAIN_SHA256=$(/usr/bin/shasum -a 256 "$helper" | awk '{print $1}')
  export PAX_DEV_KEYCHAIN_SHA256
}

setup() {
  if [[ -n "$(local_identity)" ]]; then
    echo "$name already exists in the login Keychain."
    return
  fi
  [[ -f "$keychain" ]] || { echo "Could not find your login Keychain." >&2; exit 1; }
  umask 077
  work=$(mktemp -d "${TMPDIR:-/tmp}/pax-sign.XXXXXXXX")
  trap 'rm -f "$work/key.pem" "$work/cert.pem" "$work/signing.p12"; rmdir "$work"' EXIT
  local password
  password=$(/usr/bin/openssl rand -hex 32)
  printf '%s\n' "$password" | /usr/bin/openssl req -new -x509 -newkey rsa:3072 \
    -sha256 -days 3650 -subj "/CN=$name" -passout stdin \
    -addext 'basicConstraints=critical,CA:FALSE' \
    -addext 'keyUsage=critical,digitalSignature' \
    -addext 'extendedKeyUsage=critical,codeSigning' \
    -keyout "$work/key.pem" -out "$work/cert.pem"
  printf '%s\n%s\n' "$password" "$password" | /usr/bin/openssl pkcs12 -export \
    -passin stdin -passout stdin -inkey "$work/key.pem" -in "$work/cert.pem" \
    -out "$work/signing.p12"
  # Only codesign gets access to this non-exportable key. Leave certificate
  # trust settings and the permissions of all existing Keychain items alone.
  /usr/bin/security import "$work/signing.p12" -k "$keychain" -P "$password" -x -T /usr/bin/codesign
  [[ -n "$(local_identity)" ]] || { echo "Cannot find the imported identity." >&2; exit 1; }
  echo "Installed $name for local Pax builds."
}

action=$1
shift
case "$action" in
  setup) setup ;;
  run)
    unset PAX_DEV_KEYCHAIN_SHA256
    # Cargo also invokes the runner for tests, examples and benchmarks.
    if [[ ${1##*/} == pax ]]; then
      identity=$(local_identity)
      if [[ -n "$identity" ]]; then
        if [[ ! "$identity" =~ ^[[:xdigit:]]{40}$ ]]; then
          echo "Expected one $name signing identity." >&2
          exit 1
        fi
        # Give the signed Mach-O a fresh inode, including when Cargo has hard
        # linked the executable from deps. Never change a running image in place.
        signed=$(mktemp "$1.signed.XXXXXXXX")
        trap 'rm -f "$signed"' EXIT
        /bin/cp -c "$1" "$signed" || /bin/cp "$1" "$signed"
        chmod +x "$signed"
        sign_dev_binary "$signed" com.carter.pax.dev
        mv -f "$signed" "$1"
        trap - EXIT
        if [[ "$1" == */debug/pax ]]; then
          prepare_dev_keychain "$1"
        fi
      else
        echo "No $name identity. Run npm run setup:mac-signing to enable the stable Keychain helper." >&2
      fi
    fi
    exec "$@"
    ;;
  build)
    if [[ -z ${APPLE_SIGNING_IDENTITY:-} ]]; then
      identity=$(local_identity)
      if [[ -n "$identity" ]]; then
        export APPLE_SIGNING_IDENTITY="$identity"
      fi
    fi
    exec tauri build --bundles app,dmg "$@"
    ;;
esac
