#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export PATH="$HOME/.cargo/bin:$PATH"
version="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
tauri_version="$(grep -m1 '"version"' src-tauri/tauri.conf.json | cut -d'"' -f4)"
if [ "$version" != "$tauri_version" ]; then
  echo "版本不一致: Cargo.toml=$version, tauri.conf.json=$tauri_version" >&2
  exit 1
fi
cargo build --release --locked -p opentdm-desktop
name="opentdm-v2-${version}-linux-x86_64"
tmpdir="$(mktemp -d)"
trap 'rm -rf "$tmpdir"' EXIT
stage="$tmpdir/$name"
mkdir -p "$stage" target/package
install -m755 target/release/OpenTDM-V2 "$stage/OpenTDM-V2"
install -m644 LICENSE "$stage/LICENSE"
install -m644 Cargo.lock "$stage/Cargo.lock"
install -m644 docs/usage/linux-tarball.md "$stage/README.md"
python3 scripts/release_notices.py "$stage" x86_64-unknown-linux-gnu
tar -C "$tmpdir" --sort=name --owner=0 --group=0 --numeric-owner -czf "target/package/$name.tar.gz" "$name"
(cd target/package && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256" && sha256sum -c "$name.tar.gz.sha256")
echo "target/package/$name.tar.gz"
