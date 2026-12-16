#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -s) != Darwin ]]; then
  echo '请在 macOS 上构建 Universal DMG' >&2
  exit 1
fi
# 优先使用 PATH，兼容在项目内安装的 rustup。
if ! command -v cargo >/dev/null && [[ -x .tools/cargo/bin/cargo ]]; then
  export CARGO_HOME="$PWD/.tools/cargo" RUSTUP_HOME="$PWD/.tools/rustup"
  export PATH="$CARGO_HOME/bin:$PATH"
fi
config=src-tauri/tauri.conf.json
version=$(plutil -extract version raw -o - "$config")
product=$(plutil -extract productName raw -o - "$config")
identifier=$(plutil -extract identifier raw -o - "$config")
if [[ "$version" != "$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)" ]]; then
  echo 'Cargo.toml 与 tauri.conf.json 的版本不一致' >&2
  exit 1
fi
export MACOSX_DEPLOYMENT_TARGET=12.0
case $(rustc -vV | awk '/^host:/ {print $2}') in
  x86_64-apple-darwin) other=aarch64-apple-darwin ;;
  aarch64-apple-darwin) other=x86_64-apple-darwin ;;
  *) echo '需要 Intel 或 Apple Silicon macOS 工具链' >&2; exit 1 ;;
esac
# 两次构建均使用当前锁文件。显式指定产物目录，避免误取其他配置的旧二进制。
build=(cargo build --release --locked -p opentdm-desktop --target-dir target)
"${build[@]}"
"${build[@]}" --target "$other"

mkdir -p target/package
stage=$(mktemp -d "$PWD/target/package/.macos.XXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/image/$product.app"
resources="$app/Contents/Resources"
exe=OpenTDM-V2
binary="$app/Contents/MacOS/$exe"
mkdir -p "$resources" "$app/Contents/MacOS"
lipo -create "target/release/$exe" "target/$other/release/$exe" -output "$binary"
lipo "$binary" -verify_arch x86_64 arm64

# 仅从工程图标生成 icns，应用目录内只放可分发文件。
icons="$stage/icon.iconset"
mkdir "$icons"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" src-tauri/icons/icon.png --out "$icons/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" src-tauri/icons/icon.png --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$resources/icon.icns"
cp LICENSE Cargo.lock "$resources/"
python3 scripts/release_notices.py "$resources" x86_64-apple-darwin aarch64-apple-darwin
plist="$app/Contents/Info.plist"
plutil -create xml1 "$plist"
plutil -insert CFBundlePackageType -string APPL "$plist"
plutil -insert CFBundleIdentifier -string "$identifier" "$plist"
plutil -insert CFBundleName -string "$product" "$plist"
plutil -insert CFBundleExecutable -string "$exe" "$plist"
plutil -insert CFBundleIconFile -string icon.icns "$plist"
plutil -insert CFBundleShortVersionString -string "${version%%[-+]*}" "$plist"
plutil -insert CFBundleVersion -string "${version%%[-+]*}" "$plist"
plutil -insert LSMinimumSystemVersion -string "$MACOSX_DEPLOYMENT_TARGET" "$plist"
plutil -insert NSHighResolutionCapable -bool YES "$plist"
plutil -insert NSDownloadsFolderUsageDescription -string '将下载内容保存到你选择的目录。' "$plist"
plutil -lint "$plist"
codesign --force --sign - "$app"
codesign --verify --strict --all-architectures "$app"

ln -s /Applications "$stage/image/Applications"
cp docs/usage/macos-dmg.md "$stage/image/README.md"
name="OpenTDM-$version-macos-universal.dmg"
hdiutil create -quiet -volname "$product" -srcfolder "$stage/image" -format UDZO "$stage/$name"
hdiutil verify -quiet "$stage/$name"
(cd "$stage" && shasum -a 256 "$name" > "$name.sha256" && shasum -a 256 -c "$name.sha256")
mv "$stage/$name" "$stage/$name.sha256" target/package/
echo "target/package/$name"
