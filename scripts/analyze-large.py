"""复核 100 GiB 的实际字节、请求范围、暂停／重启身份与独立哈希，不以界面百分比替代完成。"""
import csv
import ctypes
import hashlib
import json
from datetime import datetime
from pathlib import Path


def read(path):
    """证据必须完整存在；不容错补全缺失阶段或把部分运行解释为通过。"""
    return json.loads(path.read_text(encoding='utf-8-sig'))


def stamp(value):
    """各进程共用本机 UTC 时钟，统一成可比较时间，不按日志行号推断先后。"""
    return datetime.fromisoformat(value.replace('Z', '+00:00')).timestamp()


def verify_resume(stage, requests):
    """每个有效断点必须对应之后的真实 Range 起点；尚未开始的分块不冒充续传证据。"""
    matches = []
    for chunk in stage['task']['chunks']:
        if not 0 < chunk['downloaded'] < chunk['end'] - chunk['start'] + 1:
            continue
        offset = chunk['start'] + chunk['downloaded']
        actual = [r for r in requests if r['start'] == offset and r['end'] == chunk['end'] and stamp(r['startedUtc']) >= stamp(stage['at'])]
        if not actual:
            raise AssertionError(f'断点未对应真实请求：{offset}')
        matches.append({'start': chunk['start'], 'savedBytes': chunk['downloaded'], 'resumedAt': offset})
    if not matches:
        raise AssertionError('没有有效断点可验证')
    return matches


def main():
    """联合读取独立预期摘要、完整输出读取结果和来源证据，保留原始体积及分配属性。"""
    root = Path(__file__).resolve().parents[1]
    evidence = root / 'artifacts/download-v1/08-acceptance'
    large = evidence / 'large'
    verified, expected, actual = (read(large / name) for name in ['verification.json', 'expected.json', 'actual.json'])
    paused = read(evidence / 'large-first/paused.json')
    saved = read(evidence / 'large-first/saved-exit.json')
    restart = read(evidence / 'large-second/restart-paused.json')
    completed = read(evidence / 'large-second/completed.json')
    assert {x['task']['id'] for x in [paused, saved, restart, completed]} == {verified['taskID']}
    assert saved['task']['downloaded'] == restart['task']['downloaded'] > paused['task']['downloaded'] > 0
    assert saved['task']['chunks'] == restart['task']['chunks']
    assert actual['matches'] and actual['sha256'] == expected['sha256'] and actual['size'] == 100 * 1024**3
    requests = [json.loads(line) for line in (large / 'requests.jsonl').read_text(encoding='utf-8').splitlines()]
    body = [r for r in requests if not r['probe']]
    faults = [r for r in body if r['fault']]
    assert len(faults) == 1 and faults[0]['reason'] == 'injected-short-read' and faults[0]['sent'] == 8 * 1024**2 + 137
    fault_offset = faults[0]['start'] + faults[0]['sent']
    assert any(r['start'] == fault_offset and r['end'] == faults[0]['end'] for r in body)
    # 请求发送量可多于最终大小（取消时在途缓冲）；最终正确性仍由全文件读取摘要证明。
    sent = sum(r['sent'] for r in body)
    assert sent >= actual['size']
    final = Path(verified['file']).resolve()
    profile = (root / 'artifacts' / verified['profile']).resolve()
    assert final.is_relative_to(profile) and final.stat().st_size == actual['size']
    attributes = ctypes.windll.kernel32.GetFileAttributesW(str(final))
    assert attributes != -1 and not attributes & 0x200, '实际文件被标记为稀疏'
    high = ctypes.c_uint32()
    size_call = ctypes.windll.kernel32.GetCompressedFileSizeW
    size_call.restype = ctypes.c_uint32
    allocated = size_call(str(final), ctypes.byref(high)) + (high.value << 32)
    samples = list(csv.DictReader((large / 'source-samples.csv').open(encoding='utf-8-sig')))
    before_restart = [r for r in samples if stamp(r['utc']) <= stamp(restart['at'])]
    assert before_restart and int(before_restart[-1]['active']) == 0
    result = {'passed': True, 'taskID': verified['taskID'], 'bytes': actual['size'], 'sha256': actual['sha256'],
              'nonSparse': True, 'allocatedBytes': allocated, 'bodyRequests': len(body), 'sentBytes': sent,
              'extraSentBytes': sent - actual['size'], 'faultBytes': faults[0]['sent'], 'faultResumeOffset': fault_offset,
              'pauseResume': verify_resume(paused, body), 'restartResume': verify_resume(restart, body),
              'restartDownloadedBytes': restart['task']['downloaded'], 'restartSourceActive': 0,
              'downloadAndMergeSeconds': stamp(completed['at']) - min(stamp(r['startedUtc']) for r in body),
              'fullFileHashSeconds': actual['seconds'], 'expectedHashSeconds': expected['seconds']}
    (large / 'independent-analysis.json').write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
