#!/bin/sh
# Build android/dist/BUA-Dive.apk, signed with a key that is made once and kept outside the repository.
# Android only updates an app signed with the same key, so back that folder up: without it every phone
# has to remove Dive and install it again.
set -eu
cd "$(dirname "$0")/.."

export JAVA_HOME="${JAVA_HOME:-/opt/homebrew/opt/openjdk@21}"
export ANDROID_HOME="${ANDROID_HOME:-/opt/homebrew/share/android-commandlinetools}"
[ -x "$JAVA_HOME/bin/keytool" ] || { echo "Install a JDK (brew install openjdk@21) or set JAVA_HOME" >&2; exit 1; }
tools="$ANDROID_HOME/build-tools/37.0.0"
[ -x "$tools/apksigner" ] || { echo "Install the Android build tools 37.0.0 or set ANDROID_HOME" >&2; exit 1; }

keys="$HOME/Library/Application Support/BUADive-Signing/android"
if [ ! -f "$keys/release.p12" ]; then
    (
        umask 077
        mkdir -p "$keys"
        rm -f "$keys/new.p12"
        openssl rand -hex 32 > "$keys/password"
        "$JAVA_HOME/bin/keytool" -genkeypair -keystore "$keys/new.p12" -storetype PKCS12 \
            -storepass:file "$keys/password" -alias dive -keyalg RSA -keysize 4096 -validity 36500 -dname "CN=BUA Dive"
        mv "$keys/new.p12" "$keys/release.p12"
    )
    echo "Made a signing key in $keys. Back it up."
fi

android/gradlew --project-dir android --quiet :app:assembleRelease
mkdir -p android/dist
"$tools/apksigner" sign --ks "$keys/release.p12" --ks-pass "file:$keys/password" --ks-key-alias dive \
    --v4-signing-enabled false --out android/dist/BUA-Dive.apk \
    android/app/build/outputs/apk/release/app-release-unsigned.apk
"$tools/apksigner" verify android/dist/BUA-Dive.apk
"$tools/aapt2" dump badging android/dist/BUA-Dive.apk | head -1
"$tools/aapt2" dump badging android/dist/BUA-Dive.apk |
    sed -n "s/^package:.*versionCode='[0-9]*\([0-9]\{5\}\)' versionName='\([^']*\)'.*/\2 \1/p" > android/dist/BUA-Dive.version
shasum -a 256 android/dist/BUA-Dive.apk
