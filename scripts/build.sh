#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case "$PWD" in /mnt/*) echo "Build in a Linux native directory." >&2; exit 1;; esac
cargo test --locked
cargo test --locked -p surge-ping
cargo test --locked -p simpleadmin-installer
cargo build --locked --release --target armv7-unknown-linux-musleabihf
cargo build --locked --release --target x86_64-pc-windows-gnu --bin simpleadmin-httpd
install -m 755 target/armv7-unknown-linux-musleabihf/release/simpleadmin-httpd development/simpleadmin/simpleadmin-httpd.armv7
install -d windows-test/bin
install -m 755 target/x86_64-pc-windows-gnu/release/simpleadmin-httpd.exe windows-test/bin/simpleadmin-httpd.exe
sha256sum development/simpleadmin/simpleadmin-httpd.armv7 windows-test/bin/simpleadmin-httpd.exe > SHA256SUMS
bash scripts/checksums.sh
# The device assistant embeds development/, so it is built after the device files are final.
cargo build --locked --release --target x86_64-pc-windows-gnu -p simpleadmin-installer
install -m 755 target/x86_64-pc-windows-gnu/release/SimpleAdmin-Setup.exe SimpleAdmin-Setup.exe
sha256sum SimpleAdmin-Setup.exe development/SHA256SUMS SHA256SUMS > target/setup-inputs.sha256
