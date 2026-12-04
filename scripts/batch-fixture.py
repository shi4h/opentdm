"""仅为批量新增验收提供小型回环文件、暂时拒绝和延迟探测，不连接公网。"""
import argparse
import json
import os
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

PAYLOAD = bytes(range(256)) * 512


class Server(ThreadingHTTPServer):
    """使用充足监听队列，防止把源端排队误判为应用的四路新增限制。"""
    request_queue_size = 128
    daemon_threads = True


class Handler(BaseHTTPRequestHandler):
    """只接受已知样本名称，记录实际探测计数，不记录原始链接或认证头。"""
    def do_GET(self):
        """范围响应使用固定内容，slow 的探测给关闭重开场景留下可观察窗口。"""
        path = urlsplit(self.path).path
        if path not in {'/a.bin', '/b.bin', '/denied.bin', '/slow.bin', '/fixed.bin'}:
            self.send_error(404)
            return
        match = re.fullmatch(r'bytes=(\d+)-(\d+)', self.headers.get('Range', ''))
        if not match:
            self.send_error(416)
            return
        start, end = map(int, match.groups())
        if not 0 <= start <= end < len(PAYLOAD):
            self.send_error(416)
            return
        probe = start == end == 0
        with self.server.guard:
            if probe:
                self.server.probes += 1
                self.server.active += 1
                self.server.peak = max(self.server.peak, self.server.active)
            else:
                self.server.bodies += 1
        try:
            if path == '/denied.bin' and not (self.server.directory / 'allow.flag').exists():
                self.send_response(403)
                self.send_header('Content-Length', '0')
                self.end_headers()
                return
            if probe and path == '/slow.bin':
                time.sleep(3)
            self.send_response(206)
            self.send_header('Content-Length', str(end-start+1))
            self.send_header('Content-Range', f'bytes {start}-{end}/{len(PAYLOAD)}')
            self.send_header('ETag', '"batch-fixture-v1"')
            self.end_headers()
            self.wfile.write(PAYLOAD[start:end+1])
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass
        finally:
            # 指标写入串行化，只保留计数供独立验收，不把测试请求正文写入日志。
            with self.server.guard:
                if probe:
                    self.server.active -= 1
                (self.server.directory / 'source-metrics.json').write_text(json.dumps({'probes': self.server.probes, 'bodies': self.server.bodies, 'activeProbes': self.server.active, 'peakProbes': self.server.peak}), encoding='utf-8')

    def log_message(self, *_):
        """不输出请求地址，避免将未来扩展的测试凭据混入访问日志。"""
        pass


def main():
    """所有文件写入显式测试证据目录，服务只绑定回环地址。"""
    parser = argparse.ArgumentParser()
    parser.add_argument('--directory', required=True, type=Path)
    parser.add_argument('--port', type=int, default=18780)
    args = parser.parse_args()
    directory = args.directory.resolve()
    directory.mkdir(parents=True, exist_ok=True)
    (directory / 'allow.flag').unlink(missing_ok=True)
    server = Server(('127.0.0.1', args.port), Handler)
    server.directory = directory
    server.guard = threading.Lock()
    server.active = server.peak = server.probes = server.bodies = 0
    (directory / 'source-ready.json').write_text(json.dumps({'pid': os.getpid(), 'port': args.port}), encoding='utf-8')
    server.serve_forever()


if __name__ == '__main__':
    main()
