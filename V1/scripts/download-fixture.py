"""生成确定性测试文件并提供本机限速 GET 下载源；仅供桌面验收，不连接公网。"""

import argparse
import hashlib
import json
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


def prepare(directory, size):
    """独占创建测试源，避免覆盖已有文件；返回真实文件及 SHA-256 证据。"""
    directory.mkdir(parents=True, exist_ok=True)
    target = directory / "expected.bin"
    digest = hashlib.sha256()
    block = bytes(range(256)) * 256
    # 输出和摘要来自同一确定性字节序列，不在内存中持有整个大文件。
    with target.open("xb") as output:
        remaining = size
        while remaining:
            data = block[:min(remaining, len(block))]
            output.write(data)
            digest.update(data)
            remaining -= len(data)
    metadata = {"size": size, "sha256": digest.hexdigest()}
    (directory / "expected.json").write_text(json.dumps(metadata, indent=2), encoding="utf-8")
    return target


class DownloadHandler(BaseHTTPRequestHandler):
    """根据真实文件偏移提供 Range，记录实际活动连接数，供资源与进度验收交叉核对。"""

    def do_GET(self):
        """只接受完整单区间 GET；每次读取至多 64 KiB，通过延时保持可观察下载过程。"""
        source = self.server.source
        size = source.stat().st_size
        start, end = 0, size - 1
        header = self.headers.get("Range")
        if header:
            match = re.fullmatch(r"bytes=(\d+)-(\d+)", header)
            if not match:
                self.send_error(416)
                return
            start, end = map(int, match.groups())
        if not 0 <= start <= end < size:
            self.send_error(416)
            return
        # 探测的一字节不计入活动正文连接；进度与并发证据按真实请求记录。
        active_request = end > start
        if active_request:
            with self.server.guard:
                self.server.active += 1
                self.server.peak = max(self.server.peak, self.server.active)
        sent = 0
        try:
            self.send_response(206 if header else 200)
            self.send_header("Content-Length", str(end - start + 1))
            self.send_header("Content-Disposition", 'attachment; filename="desktop-check.bin"')
            self.send_header("ETag", '"opentdm-fixture-1"')
            if header:
                self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
            self.end_headers()
            # 只从本次准备的文件读取，不解释请求路径为磁盘路径。
            with source.open("rb") as data:
                data.seek(start)
                while sent < end - start + 1:
                    chunk = data.read(min(65536, end - start + 1 - sent))
                    if not chunk:
                        break
                    self.wfile.write(chunk)
                    self.wfile.flush()
                    sent += len(chunk)
                    # 最后一批已经送达后不能继续计作活动连接；旧计数把末尾休眠与下一批重叠，虚报 16 路。
                    if active_request and sent < end - start + 1:
                        time.sleep(self.server.delay)
        except (ConnectionError, OSError):
            pass
        finally:
            with self.server.guard:
                if active_request:
                    self.server.active -= 1
                # 每请求一行证据，避免按数据包打印和记录无限量调试内容。
                record = {"start": start, "end": end, "sent": sent, "peak": self.server.peak, "active": self.server.active}
                with self.server.evidence.open("a", encoding="utf-8") as output:
                    output.write(json.dumps(record) + "\n")

    def log_message(self, format_string, *args):
        """关闭默认逐请求控制台输出，验收数据统一保存在项目内证据文件。"""


def main():
    """解析验收配置，仅监听回环地址，避免把测试文件服务暴露到局域网。"""
    parser = argparse.ArgumentParser(description="OpenTDM 本地下载验收源")
    parser.add_argument("--directory", required=True, type=Path)
    parser.add_argument("--port", type=int, default=18762)
    parser.add_argument("--size", type=int, default=64 * 1024 * 1024)
    parser.add_argument("--delay", type=float, default=0.2)
    options = parser.parse_args()
    source = prepare(options.directory.resolve(), options.size)
    server = ThreadingHTTPServer(("127.0.0.1", options.port), DownloadHandler)
    # 所有状态都属于本次 fixture；测试结束后关闭该辅助进程即可，不修改应用存储。
    server.source, server.delay = source, options.delay
    server.guard, server.active, server.peak = threading.Lock(), 0, 0
    server.evidence = options.directory / "requests.jsonl"
    print(f"http://127.0.0.1:{options.port}/fixture.bin", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
