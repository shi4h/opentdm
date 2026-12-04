"""仅在回环提供批量控制样本，用文件闸门控制正文、失败和迟到的恢复探测。"""
import argparse
import json
import os
import re
import select
import socket
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PAYLOAD = bytes(range(256)) * 1024


class Server(ThreadingHTTPServer):
    """阻塞正文不占用监听队列，退出时无需等待已经断开的旧连接。"""
    daemon_threads = True
    request_queue_size = 128


class Handler(BaseHTTPRequestHandler):
    """只响应固定测试文件，不读取客户端凭据或公网资源。"""
    def do_GET(self):
        """探测返回固定版本；正文闸门同时观察对端断开，让暂停真正释放旧请求。"""
        if not re.fullmatch(r'/(done|fail|slow-[0-5])\.bin', self.path):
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
            self.server.requests.append({'file': self.path[1:], 'probe': probe, 'start': start, 'end': end})
            (self.server.directory / 'source-requests.json').write_text(json.dumps(self.server.requests), encoding='utf-8')
        try:
            # 延迟仅针对显式开启后的恢复探测，给真实窗口留下切换筛选的可观察时间。
            if probe and (self.server.directory / 'delay.flag').exists():
                time.sleep(2)
            if not probe and self.path == '/fail.bin' and not (self.server.directory / 'allow.flag').exists():
                self.send_response(403)
                self.send_header('Content-Length', '0')
                self.end_headers()
                return
            self.send_response(206)
            self.send_header('Content-Length', str(end-start+1))
            self.send_header('Content-Range', f'bytes {start}-{end}/{len(PAYLOAD)}')
            self.send_header('ETag', '"control-fixture-v1"')
            self.end_headers()
            self.wfile.flush()
            # 传输一段真实前缀再等待，后续恢复必须从有效偏移读取而非只有零字节暂停。
            split = min(end + 1, start + 512)
            self.wfile.write(PAYLOAD[start:split])
            self.wfile.flush()
            if not probe and self.path.startswith('/slow-'):
                while not (self.server.directory / 'allow.flag').exists():
                    ready, _, _ = select.select([self.connection], [], [], 0.05)
                    if ready and not self.connection.recv(1, socket.MSG_PEEK):
                        return
            self.wfile.write(PAYLOAD[split:end+1])
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass

    def log_message(self, *_):
        """仅保留固定样本的区间证据，不写完整请求头或访问日志。"""
        pass


def main():
    """写入显式测试目录并记录进程身份，启动脚本不会误用已有本机服务。"""
    parser = argparse.ArgumentParser()
    parser.add_argument('--directory', required=True, type=Path)
    parser.add_argument('--port', type=int, default=18781)
    args = parser.parse_args()
    directory = args.directory.resolve()
    directory.mkdir(parents=True, exist_ok=True)
    for name in ['allow.flag', 'delay.flag']:
        (directory / name).unlink(missing_ok=True)
    server = Server(('127.0.0.1', args.port), Handler)
    server.directory, server.guard, server.requests = directory, threading.Lock(), []
    (directory / 'source-ready.json').write_text(json.dumps({'pid': os.getpid(), 'port': args.port}), encoding='utf-8')
    server.serve_forever()


if __name__ == '__main__':
    main()
