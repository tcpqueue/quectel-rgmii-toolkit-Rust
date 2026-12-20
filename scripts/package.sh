#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case "$PWD" in /mnt/*) echo "Package in a Linux native directory." >&2; exit 1;; esac
sha256sum -c SHA256SUMS
(cd development && sha256sum -c SHA256SUMS)
test -f SimpleAdmin-Setup.exe || { echo "Run scripts/build.sh first." >&2; exit 1; }
# The installer embeds the device tree. Do not mix a previous installer with new checksums.
sha256sum -c target/setup-inputs.sha256 || { echo "Installer is stale. Run scripts/build.sh." >&2; exit 1; }
git diff --quiet HEAD -- Cargo.toml Cargo.lock src vendor development installer scripts SHA256SUMS windows-test/bin || {
    echo "Commit the verified build before release packaging." >&2; exit 1;
}
for program in SimpleAdmin-Setup.exe windows-test/bin/simpleadmin-httpd.exe; do
    [[ "$(LC_ALL=C file -b "$program")" == PE32+*x86-64* ]] || { echo "Wrong Windows architecture: $program" >&2; exit 1; }
done
mkdir -p packages
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
LC_ALL=C grep -aFq "simpleadmin-httpd/$version/" windows-test/bin/simpleadmin-httpd.exe || { echo "Windows version mismatch." >&2; exit 1; }
archive="packages/quectel-rgmii-toolkit-Rust-$version-offline.zip"
rm -f "$archive"
zip -q -j "$archive" SimpleAdmin-Setup.exe
cp SimpleAdmin-Setup.exe packages/SimpleAdmin-Setup.exe
bash scripts/ota-package.sh
(cd packages && sha256sum SimpleAdmin-Setup.exe "$(basename "$archive")" "simpleadmin-ota-$version.tar.gz" simpleadmin-ota.json simpleadmin-ota.json.sig > SHA256SUMS-release.txt && cat SHA256SUMS-release.txt)
