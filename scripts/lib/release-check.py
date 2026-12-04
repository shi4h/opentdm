"""ZIP 验收辅助。校验解压的程序身份，只采集本次宿主树的 Windows 计数。"""
import hashlib
import json
from pathlib import Path
import sys
import zipfile


def unpack(archive, target):
    """核对外部和内部清单后解压到新的隔离目录，保证桌面检查运行的是指定产物。"""
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
    expected = archive.with_suffix(".zip.sha256").read_text().strip()
    assert expected == f"{checksum}  {archive.name}"
    target.mkdir()
    with zipfile.ZipFile(archive) as package:
        names = package.namelist()
        manifest = dict(line.split("  ", 1)[::-1] for line in package.read("SHA256SUMS.txt").decode().splitlines())
        assert len(names) == len(set(names)) and set(manifest) == set(names) - {"SHA256SUMS.txt"}
        # 白名单限定发行包顶层；任何子路径都必须留在新建目录内。
        public = {"OpenTDM-V2.exe", "LICENSE", "Cargo.lock", "使用说明.md", "THIRD-PARTY.md", "build-info.json"}
        assert {name for name in manifest if "/" not in name} == public
        for name, expected in manifest.items():
            assert name in public or name.startswith("licenses/")
            assert (target / name).resolve().is_relative_to(target.resolve())
            assert hashlib.sha256(package.read(name)).hexdigest() == expected
        package.extractall(target)
        info = json.loads(package.read("build-info.json"))
    return {"archive": archive.name, "sha256": checksum, "version": info["version"], "files": len(names)}


def resources(pid):
    """按宿主父子关系取样，避免把用户同时运行的其他 WebView2 加入工作集。"""
    import psutil
    host = psutil.Process(pid)
    rows = []
    for proc in [host, *host.children(recursive=True)]:
        try:
            if proc != host and proc.name().lower() != "msedgewebview2.exe":
                continue
            # 每个进程保留独立读数，便于重新计算；共享工作集页面可能重复计数。
            with proc.oneshot():
                memory = proc.memory_info()
                rows.append(dict(pid=proc.pid, host=proc == host, workingSet=memory.rss,
                                 privateBytes=memory.private, threads=proc.num_threads(), handles=proc.num_handles()))
        except psutil.NoSuchProcess:
            continue
    assert any(row["host"] for row in rows) and any(not row["host"] for row in rows)
    return rows


if __name__ == "__main__":
    if sys.argv[1] == "unpack":
        print(json.dumps(unpack(Path(sys.argv[2]), Path(sys.argv[3]))))
    elif sys.argv[1] == "resources":
        print(json.dumps(resources(int(sys.argv[2]))))
    else:
        raise ValueError("未知验收动作")
