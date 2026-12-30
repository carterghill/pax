#!/bin/bash
# Exercise the dev runner with two different signed callers and disposable
# keys. Redirect the helper to a temporary file Keychain for this test only.
set -euo pipefail
cd "$(dirname "$0")"
work=$(mktemp -d "${TMPDIR:-/tmp}/pax-keychain-test.XXXXXXXX")
chain="$work/isolated.keychain"
cleanup() {
  if [[ -f "$chain" || -f "$chain-db" ]]; then
    /usr/bin/security delete-keychain "$chain"
  fi
  rm -rf "$work"
}
trap cleanup EXIT
mkdir "$work/debug"
cp macos-signing.sh "$work/"
/usr/bin/security create-keychain -p synthetic "$chain"
cat > "$work/macos-dev-keychain.m" <<EOF
#import <Security/Security.h>
static OSStatus isolated(SecPreferencesDomain domain, SecKeychainRef *chain) {
    OSStatus status = SecKeychainOpen("$chain", chain);
    return status ?: SecKeychainUnlock(*chain, 9, "synthetic", true);
}
#define SecKeychainCopyDomainDefault isolated
#include "$PWD/macos-dev-keychain.m"
EOF
cp ../src-tauri/src/crypto_store/vault/macos/dev.rs "$work/dev.rs"
cat > "$work/client.rs" <<'EOF'
mod dev;

fn key(service: &str, action: &str, expected: i32) -> [u8; 32] {
    let helper = std::env::current_exe().unwrap().with_file_name("pax-dev-keychain");
    let mut bytes = [0; 32];
    let result = dev::request(&helper, service, &"a".repeat(64), action == "create", true, &mut bytes);
    if option_env!("WRONG_SIGNER").is_some() {
        assert!(result.is_err());
        assert_eq!(bytes, [0; 32]);
    } else {
        assert_eq!(result.unwrap(), expected);
    }
    bytes
}

fn main() {
    let mut previous = [0; 32];
    for service in ["com.carter.pax.session-v1", "com.carter.pax.matrix-crypto"] {
        if option_env!("WRONG_SIGNER").is_some() {
            key(service, "read", 0);
            continue;
        }
        if env!("BUILD") == "first" {
            key(service, "read", -25300);
            assert_eq!(key(service, "create", 0), key(service, "read", 0));
        }
        let current = key(service, "read", 0);
        assert_ne!(current, previous);
        previous = current;
    }
    println!("{} client passed", env!("BUILD"));
}
EOF

app="$work/debug/pax"
helper="$work/debug/pax-dev-keychain"
for build in first second; do
  BUILD="$build" rustc --edition=2021 "$work/client.rs" -o "$app"
  bash "$work/macos-signing.sh" run "$app"
  /usr/bin/codesign -dv --verbose=4 "$app" 2>&1 | grep '^CDHash=' > "$work/$build.hash"
  /usr/bin/stat -f '%i' "$helper" > "$work/$build.inode"
done
if cmp -s "$work/first.hash" "$work/second.hash"; then
  echo "Expected different app code hashes." >&2
  exit 1
fi
cmp "$work/first.inode" "$work/second.inode"
WRONG_SIGNER=1 BUILD=unauthorized rustc --edition=2021 "$work/client.rs" -o "$app"
/usr/bin/codesign --force --sign - --identifier com.carter.pax.dev "$app"
"$app"
