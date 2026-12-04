"""以原始逐进程字节构成快速红绿信号；预算失败返回非零，不修改或丢弃峰值样本。"""
import argparse
import csv
import json
from collections import defaultdict
from pathlib import Path


def main():
    """重放同一采样可稳定复现预算判断，缺失进程或不一致汇总也直接失败。"""
    parser = argparse.ArgumentParser()
    parser.add_argument('directory', type=Path)
    parser.add_argument('--budget', type=float, required=True)
    parser.add_argument('--output', type=Path)
    args = parser.parse_args()
    samples = list(csv.DictReader((args.directory / 'samples.csv').open(encoding='utf-8-sig')))
    totals = defaultdict(int)
    for row in csv.DictReader((args.directory / 'processes.csv').open(encoding='utf-8-sig')):
        totals[row['Sample']] += int(row['PrivateBytes'])
    for row in samples:
        assert abs(totals[row['Sample']] / 1024**2 - float(row['PrivateMiB'])) < 1e-6
    stable = [r for r in samples if r['Phase'] == 'stable']
    peak = max(stable, key=lambda r: float(r['PrivateMiB']))
    result = {'passed': float(peak['PrivateMiB']) <= args.budget, 'budgetMiB': args.budget,
              'peakMiB': float(peak['PrivateMiB']), 'peakSample': peak['Sample'], 'peakUtc': peak['TimestampUtc'],
              'samples': len(stable), 'overBudgetSamples': sum(float(r['PrivateMiB']) > args.budget for r in stable), 'rawSumsMatch': True}
    if args.output:
        args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(result, ensure_ascii=False))
    raise SystemExit(0 if result['passed'] else 1)


if __name__ == '__main__':
    main()
