"""清理前独立核对本轮低速性能样本的实际分块前缀，保留长度与摘要证据。"""
import hashlib
import json
import re
import struct
from pathlib import Path


def main():
    """只读取采样元数据实际引用的 v1-08 profile，不搜索或打开用户正常任务库。"""
    root = Path(__file__).resolve().parents[1]
    profiles = set()
    for path in (root / 'artifacts').glob('v1-08-*/**/environment.json'):
        meta = json.loads(path.read_text(encoding='utf-8-sig'))
        profile = Path(meta['WebViewProfile']).parents[1]
        if profile.parent == root / 'artifacts' and re.fullmatch(r'v1-08-[A-Za-z0-9_-]+', profile.name):
            profiles.add(profile)
    pattern = bytes(range(256)) * 4096
    reports = []
    for profile in sorted(profiles):
        database = json.loads((profile / 'app-data/tasks.json').read_text(encoding='utf-8-sig'))
        for record in database['records']:
            if record['meta']['filename'] != 'performance.bin':
                continue
            assert record['state'] == 'paused' and re.fullmatch('[a-f0-9]{32}', record['id'])
            digest = hashlib.sha256()
            total = 0
            for index, chunk in enumerate(record['chunks']):
                path = profile / 'app-data/chunks' / record['id'] / f'{index}.part'
                if not path.exists():
                    assert chunk['downloaded'] == 0
                    continue
                assert path.stat().st_size == chunk['downloaded']
                offset = chunk['start']
                with path.open('rb') as source:
                    while data := source.read(min(1024**2 - offset % 1024**2, chunk['end'] - offset + 1)):
                        within = offset % 1024**2
                        expected = bytearray(pattern[within:within+len(data)])
                        if within < 8:
                            header = struct.pack('<Q', offset // 1024**2)
                            expected[:min(8-within, len(data))] = header[within:within+min(8-within, len(data))]
                        assert data == expected, f'性能样本内容不匹配：{profile.name}/{index}'
                        digest.update(data)
                        offset += len(data)
                        total += len(data)
            reports.append({'profile': profile.name, 'id': record['id'], 'bytes': total, 'prefixesMatch': True,
                            'concatenatedPrefixSHA256': digest.hexdigest().upper()})
    output = root / 'artifacts/download-v1/08-acceptance/performance-prefixes.json'
    output.write_text(json.dumps(reports, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(reports, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
