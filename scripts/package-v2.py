"""从锁定的 Windows 发布构建生成便携包。由 rust-v2.ps1 package 调用。"""
import hashlib
import json
import os
from pathlib import Path
import struct
import tempfile
import tomllib
import zipfile

from release_notices import ROOT, WINDOWS as TARGET, notices, run

EXE = "OpenTDM-V2.exe"


def digest(data):
    """统一使用小写 SHA-256，供文件清单及外部 ZIP 校验复用。"""
    return hashlib.sha256(data).hexdigest()


def json_bytes(data):
    """采用固定 UTF-8、排序与行尾，使相同构建输入可逐字节复核。"""
    return (json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode()


def sources():
    """登记实际参与构建的工作树文件，包括尚未提交的实现，排除生成目录与本机数据。"""
    inputs = ["Cargo.lock", "Cargo.toml", "rust-toolchain.toml", "crates", "frontend",
              "src-tauri", "scripts/package-v2.py", "scripts/release_notices.py", "scripts/rust-v2.ps1", "LICENSE",
              "docs/usage/windows-zip.md", "docs/reference/release-licenses"]
    paths = run("git", "-c", "core.quotepath=false", "ls-files", "-co", "--exclude-standard", "--", *inputs)
    return {p: digest((ROOT / p).read_bytes()) for p in sorted(set(paths.splitlines())) if (ROOT / p).is_file()}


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
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text("utf-8"))
    checksums = {(p["name"], p["version"]): p["checksum"] for p in lock["package"] if "checksum" in p}
    components = notices(files, [TARGET])
    for component in components:
        component["sha256"] = checksums[component["name"], component["version"]]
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
