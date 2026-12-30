#!/bin/sh
# Makes this Mac's own code signing certificate, once. package-mac.sh signs with it, so macOS keeps
# the permissions it gave BUA Dive when a new build replaces the old one.
# The certificate stays in its own keychain. Your login keychain is not changed.
set -eu
umask 077
dir="${BUADIVE_SIGNING_DIR:-$HOME/Library/Application Support/BUADive-Signing}"

# A second certificate would make every permission disappear, so never replace what is there.
if [ -e "$dir" ]; then
    if [ -f "$dir/signing.keychain-db" ] && [ -f "$dir/password" ]; then
        echo "The signing certificate already exists in $dir"
        exit 0
    fi
    echo "$dir exists but is incomplete. Restore it from a backup, or move it away to make a new certificate." >&2
    exit 1
fi

mkdir -p "$(dirname "$dir")"
work=$(mktemp -d "$dir.XXXXXX")
keychain="$work/signing.keychain-db"

# Creating a keychain can add it to the search list.
cleanup() {
    security list-keychains -d user | grep -vF "\"$keychain\"" | tr '\n' ' ' | xargs security list-keychains -d user -s
    [ ! -d "$work" ] || { security delete-keychain "$keychain" 2>/dev/null || true; rm -rf "$work"; }
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

/usr/bin/openssl rand -hex 32 > "$work/password"
cat > "$work/request" <<'END'
[req]
distinguished_name = name
x509_extensions = usage
prompt = no
[name]
CN = BUA Dive Local Signing
[usage]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
END
/usr/bin/openssl req -x509 -newkey rsa:2048 -sha256 -days 7300 -nodes -config "$work/request" \
    -keyout "$work/key.pem" -out "$work/certificate.pem" 2>/dev/null
/usr/bin/openssl pkcs12 -export -name "BUA Dive Local Signing" -inkey "$work/key.pem" \
    -in "$work/certificate.pem" -out "$work/identity.p12" -passout "file:$work/password"

# Commands on standard input keep the password out of the process list.
password=$(cat "$work/password")
security -i >/dev/null <<END
create-keychain -p $password "$keychain"
set-keychain-settings "$keychain"
unlock-keychain -p $password "$keychain"
import "$work/identity.p12" -k "$keychain" -f pkcs12 -P $password -T /usr/bin/codesign
set-key-partition-list -S apple-tool:,apple: -s -k $password "$keychain"
END
rm "$work/request" "$work/key.pem" "$work/identity.p12"

security find-identity -p codesigning "$keychain" | grep -q "BUA Dive Local Signing" || {
    echo "macOS did not accept the certificate" >&2
    exit 1
}
mv "$work" "$dir"
echo "Made a signing certificate in $dir. Back this folder up: without it, a new build asks for every permission again."
