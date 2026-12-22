#!/bin/sh
# Builds the release for this kind of machine into target/release-files.
# To have macOS open it without a warning on other computers, set
# SECRET_SIGN_AS to a "Developer ID Application" identity, and
# SECRET_NOTARY_PROFILE to a profile made with `xcrun notarytool store-credentials`.
set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
target=$(rustc -vV | sed -n 's/^host: //p')
name="secret-$version-$target"
out=target/release-files

cargo build --release --locked -p secret-cli
rm -rf "${out:?}/$name"
mkdir -p "$out/$name"
cp target/release/secret README.md "$out/$name/"
cp docs/settings.md "$out/$name/settings.md"
if [ -n "${SECRET_SIGN_AS:-}" ]; then
    codesign --force --timestamp --options runtime --sign "$SECRET_SIGN_AS" "$out/$name/secret"
    if [ -n "${SECRET_NOTARY_PROFILE:-}" ]; then
        ditto -c -k "$out/$name/secret" "$out/$name.zip"
        xcrun notarytool submit "$out/$name.zip" --keychain-profile "$SECRET_NOTARY_PROFILE" --wait
        rm "$out/$name.zip"
    fi
fi
[ "$("$out/$name/secret" --version)" = "secret $version" ]
tar -czf "$out/$name.tar.gz" -C "$out" "$name"
rm -rf "${out:?}/$name"
(cd "$out" && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
echo "$out/$name.tar.gz"
