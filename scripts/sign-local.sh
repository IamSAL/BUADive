#!/bin/sh
# sign-local.sh APP: signs a bundle with the certificate from make-signing-identity.sh.
set -eu
signing="${BUADIVE_SIGNING_DIR:-$HOME/Library/Application Support/BUADive-Signing}"
keychain="$signing/signing.keychain-db"

# codesign only finds the certificate while its keychain is on the search list.
others() { security list-keychains -d user | grep -vF "\"$keychain\"" | tr '\n' ' '; }
cleanup() {
    others | xargs security list-keychains -d user -s
    security lock-keychain "$keychain"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

# With the keychain still locked, codesign would ask for its password in a dialog.
password=$(cat "$signing/password")
# On standard input the password stays out of the process list.
printf 'unlock-keychain -p "%s" "%s"\n' "$password" "$keychain" | security -i
others | xargs sh -c 'security list-keychains -d user -s "$@" "$0"' "$keychain"
identity=$(security find-identity -p codesigning "$keychain" | awk '/BUA Dive Local Signing/ { print $2; exit }')
[ -n "$identity" ] || { echo "No signing certificate in $keychain" >&2; exit 1; }
codesign --force --timestamp=none --options runtime --entitlements "$(dirname "$0")/entitlements.plist" \
    --keychain "$keychain" --sign "$identity" "$1"
