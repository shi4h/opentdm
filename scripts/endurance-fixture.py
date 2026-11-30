"""提供足量真实文件、可解除限速及逐秒连接证据，供最终活动与耐久验收。"""

import argparse
import csv
import importlib.util
import json
import re
import threading
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

spec = importlib.util.spec_from_file_location("download_fixture", Path(__file__).with_name("download-fixture.py"))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class EnduranceServer(ThreadingHTTPServer):
    """允许八个正文连接同时建立，避免监听队列自身制造与产品无关的连接重试。"""
    request_queue_size = 32
    daemon_threads = True


class EnduranceHandler(BaseHTTPRequestHandler):
    """仅服务预先生成的文件；一字节元数据探测不计作活动传输。"""

    def do_GET(self):
        """按请求区间真实读盘并发送，每段成功写入后累计发送量；异常结束也保存请求证据。"""
        if self.path != "/endurance.bin":
            self.send_error(404)
            return
        match = re.fullmatch(r"bytes=(\d+)-(\d+)", self.headers.get("Range", ""))
        if not match:
            self.send_error(416)
            return
        start, end = map(int, match.groups())
        if not 0 <= start <= end < self.server.size:
            self.send_error(416)
            return
        # 请求开始与结束都使用同一计数锁，逐秒记录能独立判断八路传输是否真正维持。
        active = end > start
        began, sent = time.time(), 0
        with self.server.guard:
            self.server.active += int(active)
        try:
            self.send_response(206)
            self.send_header("Content-Length", str(end - start + 1))
            self.send_header("Content-Range", f"bytes {start}-{end}/{self.server.size}")
            self.send_header("ETag", '"endurance-v1"')
            self.send_header("Content-Disposition", 'attachment; filename="endurance.bin"')
            self.end_headers()
            with self.server.source.open("rb") as source:
                source.seek(start)
                while sent < end - start + 1:
                    block = source.read(min(16384, end - start + 1 - sent))
                    self.wfile.write(block)
                    self.wfile.flush()
                    sent += len(block)
                    # 只累计正文，探测字节单独留在请求日志；限速解除仅影响测试源。
                    with self.server.guard:
                        if active:
                            self.server.sent += len(block)
                    if active and sent < end - start + 1:
                        delay = float(self.server.control.read_text(encoding="utf-8-sig").strip())
                        if delay > 0:
                            time.sleep(min(delay, 2))
        except (OSError, ConnectionError):
            pass
        finally:
            with self.server.guard:
                self.server.active -= int(active)
                record = {"start": start, "end": end, "sent": sent, "startedUnix": began, "endedUnix": time.time()}
                with self.server.requests.open("a", encoding="utf-8") as output:
                    output.write(json.dumps(record) + "\n")

    def log_message(self, *_):
        """关闭控制台逐请求日志，证据统一写入本轮项目目录。"""


def sample_source(server, directory):
    """逐秒记录真实连接及累计字节，使用单调时钟调度并保留 UTC 供应用内存采样对齐。"""
    began, previous, index = time.monotonic(), 0, 0
    with (directory / "source-samples.csv").open("x", newline="", encoding="utf-8") as output:
        writer = csv.DictWriter(output, fieldnames=["utc", "elapsed", "active", "sent", "delta"])
        writer.writeheader()
        while True:
            with server.guard:
                active, sent = server.active, server.sent
            writer.writerow({"utc": datetime.now(timezone.utc).isoformat(), "elapsed": time.monotonic() - began,
                             "active": active, "sent": sent, "delta": sent - previous})
            output.flush()
            previous, index = sent, index + 1
            time.sleep(max(0, began + index - time.monotonic()))


def main():
    """在新证据目录生成 2 GiB 确定性文件；每路默认 16 KiB/s，首批区间可持续约 68 分钟。"""
    parser = argparse.ArgumentParser()
    parser.add_argument("--directory", required=True, type=Path)
    parser.add_argument("--port", type=int, default=18770)
    options = parser.parse_args()
    directory = options.directory.resolve()
    source = fixture.prepare(directory, 2 * 1024 * 1024 * 1024)
    server = EnduranceServer(("127.0.0.1", options.port), EnduranceHandler)
    server.source, server.size = source, source.stat().st_size
    server.guard, server.active, server.sent = threading.Lock(), 0, 0
    server.requests, server.control = directory / "requests.jsonl", directory / "delay.txt"
    server.control.write_text("1", encoding="utf-8")
    threading.Thread(target=sample_source, args=(server, directory), daemon=True).start()
    print(f"http://127.0.0.1:{options.port}/endurance.bin", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
