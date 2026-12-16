"""收集发行目标的 Cargo 依赖及许可原文，供三端打包复用。"""
import argparse
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
EXTRA = ROOT / "docs/reference/release-licenses"
WINDOWS = "x86_64-pc-windows-msvc"


def run(*args):
    """从项目目录读取工具输出，失败中止打包以免分发现有的旧产物。"""
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8").strip()


def dependencies(targets):
    """合并各目标的普通和构建依赖，按 Cargo 解析的路径定位源码。"""
    selected = set()
    packages = {}
    for target in targets:
        graph = run("cargo", "tree", "--locked", "--target", target, "-p", "opentdm-desktop",
                    "--edges", "normal,build", "--prefix", "none", "--format", "{p}")
        selected.update(re.findall(r"^(\S+) v(\S+)", graph, re.M))
    # 交叉构建时，构建依赖还可能使用宿主平台的库。
    host = run("rustc", "--print", "host-tuple")
    for platform in sorted(set(targets) | {host}):
        metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                                  "--filter-platform", platform))
        for package in metadata["packages"]:
            packages[package["name"], package["version"]] = package
    if not selected:
        raise ValueError("Cargo 返回空依赖图")
    for key in sorted(selected):
        package = packages[key]
        if package["name"] in {"opentdm-engine", "opentdm-app", "opentdm-desktop"} and not package["source"]:
            continue
        if package["source"] != "registry+https://github.com/rust-lang/crates.io-index":
            raise ValueError(f"无法识别来源的依赖 {key}")
        yield package


def notices(files, targets):
    """收集原始许可证，保留版权、例外、NOTICE 与来源。"""
    components = []
    lines = ["# 第三方组件", "", "构建目标 " + "、".join(targets), "",
             "以下包含普通和构建依赖。按名称和版本在 licenses/ 中查阅许可文件。", ""]
    for meta in dependencies(targets):
        name, version = meta["name"], meta["version"]
        package = Path(meta["manifest_path"]).parent
        # 多重许可与嵌套原生库声明均保留，按原路径避免覆盖同名文件。
        texts = sorted(p for p in package.rglob("*") if p.is_file() and p.suffix.lower() != ".rs"
                       and re.match(r"^(licen[cs]es?|copying|copyright|notice|unlicense|patents|exception)([.-]|$)", p.name, re.I))
        if meta["license_file"]:
            explicit = package / meta["license_file"]
            if explicit not in texts:
                texts.append(explicit)
        prefix = f"licenses/{name}-{version}/"
        for path in texts:
            files[prefix + path.relative_to(package).as_posix()] = path.read_bytes()
        if not texts:
            # 部分 crate 发布时省略了仓库根目录的许可文件，按锁定源码的原文补齐。
            supplements = {
                "alloc-stdlib": ["alloc-stdlib-BSD.txt"],
                "assert_cfg": ["assert_cfg-Zlib.txt"],
                "commoncrypto": ["commoncrypto-MIT.txt"],
                "commoncrypto-sys": ["commoncrypto-MIT.txt"],
                "dlopen2": ["dlopen2-MIT.txt"],
                "dlopen2_derive": ["dlopen2-MIT.txt"],
                "governor": ["governor-MIT.txt"],
                "lazy-regex-proc_macros": ["lazy-regex-MIT.txt"],
                "selectors": ["selectors-MPL.txt"],
                "suppaftp": ["Apache-2.0.txt", "suppaftp-MIT.txt"],
            }.get(name)
            if meta["repository"] == "https://github.com/madsmtm/objc2" and "MIT" in meta["license"]:
                supplements = ["objc2-LICENSE.md", "objc2-MIT.txt"]
            if name in {"webview2-com", "webview2-com-sys", "webview2-com-macros"}:
                supplements = ["webview2-rs-MIT.txt"]
            # rqbit 工作区的这些组件共用上游版权声明与 Apache 2.0 许可。
            if name in {"librqbit", "librqbit-bencode", "librqbit-buffers", "librqbit-clone-to-owned",
                        "librqbit-core", "librqbit-dht", "librqbit-lsd", "librqbit-peer-protocol",
                        "librqbit-sha1-wrapper", "librqbit-tracker-comms", "librqbit-upnp"}:
                supplements = ["rqbit-Apache.txt", "Apache-2.0.txt"]
            if not supplements:
                raise ValueError(f"缺少原始许可证 {name}-{version}")
            for filename in supplements:
                files[prefix + filename] = (EXTRA / filename).read_bytes()
        component = {"name": name, "version": version, "license": meta["license"] or meta["license_file"],
                     "source": f"https://static.crates.io/crates/{name}/{name}-{version}.crate"}
        components.append(component)
        lines.append(f"- {name} {version} — {component['license']}。[本版本源码]({component['source']})")
    rust_doc = Path(run("rustc", "--print", "sysroot")) / "share/doc/rust"
    files["licenses/Rust/COPYRIGHT-library.html"] = (rust_doc / "COPYRIGHT-library.html").read_bytes()
    lines += ["", "Rust 标准库声明见 licenses/Rust。",
              "SQLite 随 libsqlite3-sys 编译。[SQLite 来源与声明](https://sqlite.org/copyright.html)"]
    if WINDOWS in targets:
        for path in sorted(EXTRA.glob("WebView2SDK-*")):
            files["licenses/WebView2-SDK/" + path.name] = path.read_bytes()
        lines.append("WebView2 SDK 1.0.3800.47 的加载器条款及声明见 licenses/WebView2-SDK。")
    files["THIRD-PARTY.md"] = ("\n".join(lines) + "\n").encode()
    return components


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("targets", nargs="+")
    args = parser.parse_args()
    files = {}
    notices(files, args.targets)
    for name, data in files.items():
        path = args.output / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
