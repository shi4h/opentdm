"""在项目内控制断流、503 与恢复，供失败诊断和原任务重试的真实桌面验收。"""

import argparse
import importlib.util
import json
import re
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path

spec = importlib.util.spec_from_file_location("download_fixture", Path(__file__).with_name("download-fixture.py"))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class FailureHandler(fixture.DownloadHandler):
    """保持源版本及探测稳定，只切换正文行为；不记录 URL、查询参数或请求凭据。"""

    def do_GET(self):
        """从本地控制文件选择故障，正常模式复用已经验证的限速 Range 响应。"""
        mode = self.server.control.read_text(encoding="utf-8-sig").strip()
        header = self.headers.get("Range", "")
        if header == "bytes=0-0" or mode == "normal":
            super().do_GET()
            return
        match = re.fullmatch(r"bytes=(\d+)-(\d+)", header)
        if not match:
            self.send_error(416)
            return
        start, end = map(int, match.groups())
        size = self.server.source.stat().st_size
        if not 0 <= start <= end < size:
            self.send_error(416)
            return
        # 断流模式真实发送前缀后关闭连接；其他模式给出明确永久或暂时状态码。
        sent = 0
        try:
            if mode == "disconnect":
                self.send_response(206)
                self.send_header("Content-Length", str(end - start + 1))
                self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
                self.send_header("ETag", '"opentdm-fixture-1"')
                self.end_headers()
                with self.server.source.open("rb") as source:
                    source.seek(start)
                    data = source.read(min(65536, end - start + 1))
                self.wfile.write(data)
                self.wfile.flush()
                sent = len(data)
            else:
                self.send_response(403 if mode == "denied" else 503)
                self.send_header("Content-Length", "0")
                self.end_headers()
        except (ConnectionError, OSError):
            pass
        finally:
            self.close_connection = True
            with self.server.guard:
                with self.server.evidence.open("a", encoding="utf-8") as output:
                    output.write(json.dumps({"start": start, "end": end, "sent": sent, "mode": mode}) + "\n")


def main():
    """仅监听本机回环地址，所有测试文件和模式控制均留在指定项目证据目录。"""
    parser = argparse.ArgumentParser(description="OpenTDM 失败恢复验收源")
    parser.add_argument("--directory", required=True, type=Path)
    parser.add_argument("--port", type=int, default=18765)
    args = parser.parse_args()
    directory = args.directory.resolve()
    source = fixture.prepare(directory, 16 * 1024 * 1024)
    server = ThreadingHTTPServer(("127.0.0.1", args.port), FailureHandler)
    server.source, server.delay = source, 0.3
    server.guard, server.active, server.peak = threading.Lock(), 0, 0
    server.evidence, server.control = directory / "requests.jsonl", directory / "mode.txt"
    server.control.write_text("disconnect", encoding="utf-8")
    print(f"http://127.0.0.1:{args.port}/fixture.bin", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
