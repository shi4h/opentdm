#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --locked -p opentdm-desktop
version="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
name="opentdm-v2-${version}-linux-x86_64"
stage="$(mktemp -d)/$name"
mkdir -p "$stage" target/package
install -m755 target/release/OpenTDM-V2 "$stage/OpenTDM-V2"
install -m644 LICENSE "$stage/LICENSE"
install -m644 docs/usage/linux-tarball.md "$stage/README.md"
tar -C "$(dirname "$stage")" --sort=name --owner=0 --group=0 --numeric-owner -czf "target/package/$name.tar.gz" "$name"
(cd target/package && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
echo "target/package/$name.tar.gz"
