"""从锁定的 Windows 发布构建生成便携包。由 rust-v2.ps1 package 调用。"""
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-pc-windows-msvc"
EXE = "OpenTDM-V2.exe"
EXTRA = ROOT / "docs/reference/release-licenses"


def run(*args):
    """从项目目录读取工具输出，失败中止打包以免分发现有的旧产物。"""
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8").strip()


def digest(data):
    """统一使用小写 SHA-256，供文件清单及外部 ZIP 校验复用。"""
    return hashlib.sha256(data).hexdigest()


def json_bytes(data):
    """采用固定 UTF-8、排序与行尾，使相同构建输入可逐字节复核。"""
    return (json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode()


def sources():
    """登记实际参与构建的工作树文件，包括尚未提交的实现，排除生成目录与本机数据。"""
    inputs = ["Cargo.lock", "Cargo.toml", "rust-toolchain.toml", "crates", "frontend",
              "src-tauri", "scripts/package-v2.py", "scripts/rust-v2.ps1", "LICENSE",
              "docs/usage/windows-zip.md", "docs/reference/release-licenses"]
    paths = run("git", "-c", "core.quotepath=false", "ls-files", "-co", "--exclude-standard", "--", *inputs)
    return {p: digest((ROOT / p).read_bytes()) for p in sorted(set(paths.splitlines())) if (ROOT / p).is_file()}


def notices(files):
    """从当前 Windows 普通及构建依赖图收集原始许可证，保留版权、例外、NOTICE 与来源。"""
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text("utf-8"))
    checksums = {(p["name"], p["version"]): p["checksum"] for p in lock["package"] if "checksum" in p}
    graph = run("cargo", "tree", "--locked", "--target", TARGET, "-p", "opentdm-desktop",
                "--edges", "normal,build", "--prefix", "none", "--format", "{p}")
    registry = Path(os.environ["CARGO_HOME"]) / "registry/src"
    components = []
    lines = ["# 第三方组件", "", "以下为 Windows x64 锁定依赖图（含构建依赖）。原始许可按组件存于 licenses/。", ""]
    for name, version in sorted(set(re.findall(r"^(\S+) v(\S+)", graph, re.M))):
        if (name, version) not in checksums:
            if name not in {"opentdm-engine", "opentdm-app", "opentdm-desktop"}:
                raise ValueError(f"无法识别来源的依赖 {name}")
            continue
        package = next(registry.glob(f"*/{name}-{version}"))
        meta = tomllib.loads((package / "Cargo.toml").read_text("utf-8"))["package"]
        # 多重许可与嵌套原生库声明均保留，按原路径避免覆盖同名文件。
        texts = sorted(p for p in package.rglob("*") if p.is_file()
                       and re.match(r"^(licen[cs]es?|copying|copyright|notice|unlicense|patents|exception)([.-]|$)", p.name, re.I))
        prefix = f"licenses/{name}-{version}/"
        for path in texts:
            files[prefix + path.relative_to(package).as_posix()] = path.read_bytes()
        if not texts:
            # 部分 crate 发布时省略了仓库根目录的许可文件，按锁定源码的原文补齐。
            supplements = {
                "alloc-stdlib": ["alloc-stdlib-BSD.txt"],
                "assert_cfg": ["assert_cfg-Zlib.txt"],
                "governor": ["governor-MIT.txt"],
                "lazy-regex-proc_macros": ["lazy-regex-MIT.txt"],
                "selectors": ["selectors-MPL.txt"],
                "suppaftp": ["Apache-2.0.txt", "suppaftp-MIT.txt"],
            }.get(name)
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
        component = {"name": name, "version": version, "license": meta.get("license", meta.get("license-file")),
                     "sha256": checksums[name, version], "source": f"https://static.crates.io/crates/{name}/{name}-{version}.crate"}
        components.append(component)
        lines.append(f"- {name} {version} — {component['license']}。[本版本源码]({component['source']})")
    # SDK 加载器与 Rust 绑定分别声明，系统 WebView2 Runtime 由 Windows 环境提供。
    for path in sorted(EXTRA.glob("WebView2SDK-*")):
        files["licenses/WebView2-SDK/" + path.name] = path.read_bytes()
    rust_doc = Path(run("rustc", "--print", "sysroot")) / "share/doc/rust"
    files["licenses/Rust/COPYRIGHT-library.html"] = (rust_doc / "COPYRIGHT-library.html").read_bytes()
    lines += ["", "Rust 标准库声明见 licenses/Rust。WebView2 SDK 1.0.3800.47 的加载器条款及声明见 licenses/WebView2-SDK。",
              "SQLite 随 libsqlite3-sys 编译。[SQLite 来源与声明](https://sqlite.org/copyright.html)"]
    files["THIRD-PARTY.md"] = ("\n".join(lines) + "\n").encode()
    return components


def package():
    """仅将本次 release 二进制及公开文件写入 ZIP，校验归档后原子替换同版本 V2 包。"""
    os.chdir(ROOT)
    version = tomllib.loads(Path("Cargo.toml").read_text("utf-8"))["workspace"]["package"]["version"]
    assert version == json.loads(Path("src-tauri/tauri.conf.json").read_text("utf-8"))["version"]
    compiler = run("rustc", "-vV")
    if f"host: {TARGET}" not in compiler:
        raise ValueError("发布入口要求 Windows x64 MSVC 工具链")
    executable = (ROOT / "target/release" / EXE).read_bytes()
    offset = struct.unpack_from("<I", executable, 60)[0]
    if executable[offset:offset + 6] != b"PE\0\0\x64\x86":
        raise ValueError("可执行文件不是 Windows AMD64 PE")
    files = {EXE: executable, "LICENSE": Path("LICENSE").read_bytes(), "Cargo.lock": Path("Cargo.lock").read_bytes(),
             "使用说明.md": Path("docs/usage/windows-zip.md").read_bytes()}
    components = notices(files)
    inputs = sources()
    files["build-info.json"] = json_bytes({"version": version, "target": TARGET, "profile": "release",
        "baseCommit": run("git", "rev-parse", "HEAD"), "worktreeModified": bool(run("git", "status", "--porcelain")),
        "inputFiles": inputs, "inputSHA256": digest(json_bytes(inputs)), "rustc": compiler, "cargo": run("cargo", "-V"),
        "exeSHA256": digest(executable), "dependencies": components})
    # 文件名和归档元数据固定；临时输出与目标同卷，失败时原包仍可使用。
    files["SHA256SUMS.txt"] = "".join(f"{digest(v)}  {k}\n" for k, v in sorted(files.items())).encode()
    out = ROOT / "dist/rust-v2"
    out.mkdir(parents=True, exist_ok=True)
    archive = out / f"OpenTDM-{version}-windows-x64.zip"
    with tempfile.TemporaryDirectory(dir=out) as staging:
        tmp = Path(staging) / archive.name
        with zipfile.ZipFile(tmp, "w") as z:
            for name, payload in sorted(files.items()):
                z.writestr(zipfile.ZipInfo(name), payload, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        with zipfile.ZipFile(tmp) as z:
            if z.testzip() is not None:
                raise ValueError("ZIP 完整性校验失败")
        checksum = digest(tmp.read_bytes())
        sidecar = tmp.with_suffix(".zip.sha256")
        sidecar.write_text(f"{checksum}  {archive.name}\n", encoding="ascii")
        tmp.replace(archive)
        sidecar.replace(archive.with_suffix(".zip.sha256"))
    print(f"{archive}\nSHA-256 {checksum}")


if __name__ == "__main__":
    package()
