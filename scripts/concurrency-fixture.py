"""提供低速确定性大文件流，用于并发与资源采样；只传输实际读取部分，不分配完整源文件。"""
import argparse
import json
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Server(ThreadingHTTPServer):
    """充足的监听队列避免把本机连接排队误当成下载器并发限制。"""
    request_queue_size = 128
    daemon_threads = True


class Handler(BaseHTTPRequestHandler):
    """元数据探测不计入正文活动数，暂停断开只记为连接结束而不是下载错误。"""
    protocol_version = 'HTTP/1.1'

    def do_GET(self):
        """精确返回请求区间；统计接口只暴露计数，不记录用户链接、凭据或完整路径。"""
        if self.path == '/stats':
            with self.server.guard:
                data = json.dumps({'active': self.server.active, 'peak': self.server.peak, 'bytes': self.server.sent, 'requests': self.server.requests, 'finished': self.server.finished, 'ratePerRequest': self.server.rate}).encode()
            self.send_response(200)
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        match = re.fullmatch(r'bytes=(\d+)-(\d+)', self.headers.get('Range', ''))
        if not match:
            self.send_error(416)
            return
        start, end = map(int, match.groups())
        if not 0 <= start <= end < self.server.size:
            self.send_error(416)
            return
        self.send_response(206)
        self.send_header('Content-Length', str(end-start+1))
        self.send_header('Content-Range', f'bytes {start}-{end}/{self.server.size}')
        self.send_header('ETag', '"concurrency-fixture-v1"')
        self.send_header('Content-Disposition', 'attachment; filename="concurrency-fixture.bin"')
        self.end_headers()
        if start == end == 0:
            self.wfile.write(b'\0')
            return
        # 独立记录服务端的真实正文活动数，不使用应用配置数替代观测。
        with self.server.guard:
            self.server.active += 1
            self.server.requests += 1
            self.server.peak = max(self.server.peak, self.server.active)
        block = bytes(range(256)) * 64
        offset = start
        try:
            while offset <= end:
                count = min(len(block), end-offset+1)
                rotation = offset % 256
                data = (block + block[:256])[rotation:rotation+count]
                self.wfile.write(data)
                self.wfile.flush()
                offset += count
                with self.server.guard:
                    self.server.sent += count
                time.sleep(count/self.server.rate)
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass
        finally:
            with self.server.guard:
                self.server.active -= 1
                self.server.finished += 1

    def log_message(self, *_):
        """关闭原始访问日志，性能证据通过固定统计接口读取。"""
        pass


def main():
    """仅监听本机回环；逻辑 8 GiB 用于保持采样阶段活动，不声称完成该文件下载。"""
    parser = argparse.ArgumentParser()
    parser.add_argument('--port', type=int, default=18776)
    parser.add_argument('--rate', type=int, default=16384)
    args = parser.parse_args()
    if args.rate <= 0:
        raise ValueError('速率必须为正数')
    server = Server(('127.0.0.1', args.port), Handler)
    server.guard = threading.Lock()
    server.active = server.peak = server.sent = server.requests = server.finished = 0
    server.size = 8 * 1024**3
    server.rate = args.rate
    server.serve_forever()


if __name__ == '__main__':
    main()
