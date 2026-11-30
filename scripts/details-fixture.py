"""提供真实 Range、大文件、小文件和无 Range 下载，供详情窗口验收使用。"""

import argparse
import importlib.util
import json
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# 复用已验证的确定性源生成器；文件名保留原有命名，不复制内容生成逻辑。
spec = importlib.util.spec_from_file_location("download_fixture", Path(__file__).with_name("download-fixture.py"))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class DetailHandler(BaseHTTPRequestHandler):
    """只处理预先生成的白名单文件，不把请求路径直接映射到任意磁盘位置。"""

    def do_GET(self):
        """记录真实字节区间和并发请求；可调限速让关闭详情后仍能观察磁盘增长。"""
        name = self.path.lstrip("/")
        if name not in self.server.sources:
            self.send_error(404)
            return
        source = self.server.sources[name]
        size = source.stat().st_size
        start, end = 0, size - 1
        header = self.headers.get("Range") if name != "single.bin" else None
        if header:
            match = re.fullmatch(r"bytes=(\d+)-(\d+)", header)
            if not match:
                self.send_error(416)
                return
            start, end = map(int, match.groups())
        if not 0 <= start <= end < size:
            self.send_error(416)
            return
        active = end > start
        with self.server.guard:
            if active:
                self.server.active += 1
                self.server.peak = max(self.server.peak, self.server.active)
        sent = 0
        try:
            self.send_response(206 if header else 200)
            self.send_header("Content-Length", str(end - start + 1))
            self.send_header("ETag", '"details-v1"')
            self.send_header("Content-Disposition", f'attachment; filename="{name}"')
            if header:
                self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
            self.end_headers()
            # 流式读取保持恒定缓冲；large 的延时文件只影响测试源，不更改产品参数。
            with source.open("rb") as data:
                data.seek(start)
                while sent < end - start + 1:
                    block = data.read(min(65536, end - start + 1 - sent))
                    self.wfile.write(block)
                    self.wfile.flush()
                    sent += len(block)
                    if name == "large.bin" and sent < end - start + 1:
                        delay = float(self.server.delay_file.read_text(encoding="utf-8-sig").strip())
                        time.sleep(min(3, max(0, delay)))
        except (OSError, ConnectionError):
            pass
        finally:
            with self.server.guard:
                if active:
                    self.server.active -= 1
                record = {"file": name, "start": start, "end": end, "sent": sent, "peak": self.server.peak}
                with self.server.evidence.open("a", encoding="utf-8") as output:
                    output.write(json.dumps(record) + "\n")

    def log_message(self, *_):
        """请求明细写入项目证据文件，避免控制台重复记录。"""


def main():
    """独占生成三个确定性文件，仅监听回环地址，证据目录由调用者明确指定。"""
    parser = argparse.ArgumentParser()
    parser.add_argument("--directory", required=True, type=Path)
    parser.add_argument("--port", default=18767, type=int)
    args = parser.parse_args()
    # 独立子目录保留各文件的预期摘要，重复运行必须指定新目录以避免覆盖旧证据。
    sources = {name: fixture.prepare(args.directory / name, size) for name, size in [("large.bin", 64 * 1024 * 1024), ("small.bin", 7), ("single.bin", 128 * 1024)]}
    server = ThreadingHTTPServer(("127.0.0.1", args.port), DetailHandler)
    server.sources, server.guard = sources, threading.Lock()
    server.active, server.peak = 0, 0
    server.evidence, server.delay_file = args.directory / "requests.jsonl", args.directory / "delay.txt"
    server.delay_file.write_text("2", encoding="utf-8")
    server.serve_forever()


if __name__ == "__main__":
    main()
