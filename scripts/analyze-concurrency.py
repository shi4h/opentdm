"""独立复算并发验收原始计数与资源数据，不用配置值替代服务端实际活动数。"""
import csv
import hashlib
import json
import statistics
from datetime import datetime
from pathlib import Path


def read_rows(path):
    """读取 PowerShell 导出的 UTF-8 CSV，并保留原始时间作为对齐依据。"""
    with path.open(encoding='utf-8-sig', newline='') as source:
        return list(csv.DictReader(source))


def memory_summary(folder, budget, required):
    """复算默认场景，检查每个汇总是否等于对应完整进程组的原始私有字节之和。"""
    rows = read_rows(folder / 'samples.csv')
    processes = read_rows(folder / 'processes.csv')
    totals = {}
    previous = {}
    cpu_deltas = {}
    for row in processes:
        index = int(row['Sample'])
        totals[index] = totals.get(index, 0) + int(row['PrivateBytes'])
        key = (row['PID'], row['CreatedUtc'])
        cpu = float(row['CpuSeconds'])
        if key in previous:
            cpu_deltas[index] = cpu_deltas.get(index, 0.0) + max(0.0, cpu-previous[key])
        previous[key] = cpu
    for row in rows:
        if abs(totals[int(row['Sample'])] / 1024**2 - float(row['PrivateMiB'])) > 0.000001:
            raise AssertionError('进程组汇总不一致')
    stable = [row for row in rows if row['Phase'] == 'stable']
    if len(stable) < required:
        raise AssertionError('默认预算的稳定样本数量不足')
    memory = [float(row['PrivateMiB']) for row in stable]
    elapsed = float(stable[-1]['ElapsedSeconds']) - float(stable[0]['ElapsedSeconds'])
    return {'samples': len(stable), 'medianMiB': statistics.median(memory), 'peakMiB': max(memory), 'budgetMiB': budget,
            'passed': max(memory) <= budget, 'cpuSingleCorePercent': sum(cpu_deltas.get(int(row['Sample']), 0.0) for row in stable[1:])/elapsed*100,
            'firstUtc': stable[0]['TimestampUtc'], 'lastUtc': stable[-1]['TimestampUtc'], 'source': str(folder)}


def verify_prefixes(profile):
    """核对实际部分文件与确定性来源的前缀，不把逻辑 8 GiB 元数据当成已完成下载。"""
    data = json.loads((profile / 'app-data/tasks.json').read_text(encoding='utf-8-sig'))
    task = data['records'][0]
    total = 0
    pattern = bytes(range(256)) * 4096
    for index, chunk in enumerate(task['chunks']):
        part = profile / 'app-data/chunks' / task['id'] / f'{index}.part'
        if not part.exists():
            if chunk['downloaded'] != 0:
                raise AssertionError('声明的分块不存在')
            continue
        if part.stat().st_size != chunk['downloaded']:
            raise AssertionError('分块长度与暂停快照不一致')
        offset = chunk['start']
        with part.open('rb') as source:
            while block := source.read(len(pattern)):
                rotation = offset % 256
                expected = (pattern + pattern[:256])[rotation:rotation + len(block)]
                if hashlib.sha256(block).digest() != hashlib.sha256(expected).digest():
                    raise AssertionError('部分文件内容与来源不一致')
                offset += len(block)
                total += len(block)
    return {'state': task['state'], 'configured': task['connections'], 'actualDownloadedBytes': total, 'logicalSize': task['meta']['size'], 'prefixesMatch': True}


def main():
    """复算长采样与四档短测，并将没有覆盖的时间区间如实写入结果。"""
    root = Path(__file__).resolve().parents[1]
    evidence = root / 'artifacts/download-v1/04-concurrency'
    idle = next((root / 'artifacts/v1-04-idle').glob('*-idle'))
    active = next((root / 'artifacts/v1-04-active8').glob('*-details'))
    result = {'idle': memory_summary(idle, 150, 180), 'active8': memory_summary(active, 250, 300), 'shortCases': []}
    source = read_rows(evidence / 'source-active8.csv')
    start = datetime.fromisoformat(result['active8']['firstUtc'])
    end = datetime.fromisoformat(result['active8']['lastUtc'])
    aligned = [row for row in source if start <= datetime.fromisoformat(row['TimestampUtc']) <= end]
    if not aligned or any(int(row['Active']) != 8 or int(row['Requests']) != 8 or int(row['Finished']) != 0 for row in aligned):
        raise AssertionError('服务端活动条件不符')
    result['active8']['sourceAlignedSamples'] = len(aligned)
    result['active8']['sourceCoverageFirstUtc'] = aligned[0]['TimestampUtc']
    result['active8']['sourceCoverageLastUtc'] = aligned[-1]['TimestampUtc']
    samples = read_rows(evidence / 'short-samples.csv')
    # 独立由进程累计值复算短测，不能仅相信已经汇总好的 CPU 增量。
    process_samples = read_rows(evidence / 'short-processes.csv')
    previous, cpu_deltas, private_totals = {}, {}, {}
    for row in process_samples:
        key = (row['Connections'], row['PID'], row['CreatedTicks'])
        sample = (int(row['Connections']), int(row['Sample']))
        private_totals[sample] = private_totals.get(sample, 0) + int(row['PrivateBytes'])
        value = float(row['CpuSeconds'])
        if key in previous:
            cpu_deltas[sample] = cpu_deltas.get(sample, 0.0) + max(0.0, value-previous[key])
        previous[key] = value
    for row in samples:
        sample = (int(row['Connections']), int(row['Sample']))
        if abs(float(row['CpuSecondsDelta'])-cpu_deltas.get(sample, 0.0)) > 0.000001:
            raise AssertionError('短测 CPU 汇总不一致')
        if int(row['PrivateBytes']) != private_totals[sample]:
            raise AssertionError('短测私有提交汇总不一致')
    for count in [1, 8, 16, 32]:
        all_rows = [row for row in samples if int(row['Connections']) == count]
        rows = [row for row in all_rows if int(row['Sample']) >= 5]
        if any(int(row['SourceActive']) != count for row in rows):
            raise AssertionError('短测期间真实并发改变')
        elapsed = float(rows[-1]['Elapsed']) - float(rows[0]['Elapsed'])
        memory = [int(row['PrivateBytes']) / 1024**2 for row in rows]
        paused = json.loads((evidence / f'qa-paused-{count}.json').read_text(encoding='utf-8-sig'))
        result['shortCases'].append({'runningConnections': count, 'stableSamples': len(rows), 'sourceActiveMin': min(int(r['SourceActive']) for r in rows),
            'sourceActiveMax': max(int(r['SourceActive']) for r in rows), 'throughputKiBps': (int(rows[-1]['SourceBytes']) - int(rows[0]['SourceBytes'])) / elapsed / 1024,
            'medianMiB': statistics.median(memory), 'peakMiB': max(memory), 'allSamplesPeakMiB': max(int(r['PrivateBytes'])/1024**2 for r in all_rows),
            'cpuSingleCorePercent': sum(float(r['CpuSecondsDelta']) for r in rows[1:]) / elapsed * 100,
            'pauseMs': paused['pauseMs'], 'failed': bool(paused['task']['error'])})
    verification = json.loads((evidence / 'qa-verification.json').read_text(encoding='utf-8-sig'))
    result['qaPrefixes'] = verify_prefixes(root / 'artifacts' / verification['profile'])
    result['defaultPrefixes'] = verify_prefixes(root / 'artifacts/v1-04-performance')
    (evidence / 'independent-analysis.json').write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
