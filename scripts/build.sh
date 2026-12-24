#!/bin/sh
# Builds target/release/secret and signs it as com.umangsurana.secretbin.
# With the same name and certificate every time, macOS can recognize a new
# build as the same program, and keep the access it was given.
# Signs with your "Apple Development" certificate, unless SECRET_SIGN_AS names
# another. For builds to give to others, use scripts/release.sh.
set -eu
cd "$(dirname "$0")/.."

id=com.umangsurana.secretbin
bin=target/release/secret

cargo build --release --locked -p secret-cli
codesign --force --identifier "$id" --sign "${SECRET_SIGN_AS:-Apple Development}" "$bin"
codesign --verify --strict -R="identifier \"$id\" and anchor apple generic" "$bin"
"$bin" --version
echo "$bin is signed as $id"
