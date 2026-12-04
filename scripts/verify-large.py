"""独立计算确定性 100 GiB 预期摘要或读取实际文件，绝不生成额外源文件副本。"""
import argparse
import hashlib
import json
import struct
import time
from pathlib import Path

SIZE = 100 * 1024**3
BLOCK = 1024**2


def expected_hash():
    """用 Python 的整数打包独立实现内容定义，与 Go HTTP 发送代码不共用数据文件。"""
    body = (bytes(range(256)) * 4096)[8:]
    digest = hashlib.sha256()
    for index in range(SIZE // BLOCK):
        digest.update(struct.pack('<Q', index))
        digest.update(body)
    return digest.hexdigest().upper()


def verify_file(path):
    """顺序读取完整实际输出，大小不足或摘要不符必须失败，不能用元数据或稀疏计数替代。"""
    if path.stat().st_size != SIZE:
        raise AssertionError('最终文件大小不是 100 GiB')
    digest = hashlib.sha256()
    with path.open('rb') as source:
        while data := source.read(8 * BLOCK):
            digest.update(data)
    return digest.hexdigest().upper()


def main():
    """将实际耗时、大小和摘要单独保存，允许下载同时计算预期值但不读取未完成输出。"""
    parser = argparse.ArgumentParser()
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--file', type=Path)
    parser.add_argument('--expected', type=Path)
    args = parser.parse_args()
    started = time.monotonic()
    digest = verify_file(args.file) if args.file else expected_hash()
    result = {'size': SIZE, 'sha256': digest, 'seconds': time.monotonic() - started, 'kind': 'actual' if args.file else 'expected'}
    if args.file:
        expected = json.loads(args.expected.read_text(encoding='utf-8'))
        result['matches'] = digest == expected['sha256']
        if not result['matches']:
            raise AssertionError('最终 SHA-256 不匹配独立预期')
    args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(result, ensure_ascii=False))


if __name__ == '__main__':
    main()
