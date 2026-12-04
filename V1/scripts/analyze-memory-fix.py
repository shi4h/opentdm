"""复用失败基线的统计口径，独立复算内存修复后的原始进程、窗口和来源数据。"""
import csv
import importlib.util
import json
from argparse import Namespace
from pathlib import Path


def main():
    """只接受完整结束的本轮采样，阈值保持 150/250 MiB、10 MiB 和每分钟 0.5 MiB。"""
    root = Path(__file__).resolve().parents[1]
    evidence = root / 'artifacts/download-v1/memory-verification'
    spec = importlib.util.spec_from_file_location('acceptance', root / 'scripts/analyze-acceptance.py')
    analysis = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(analysis)
    binary = root / 'build/bin/OpenTDM-memory-fixed-qa.exe'
    # 不混用中止采样；文件夹名称与 PID 身份、完整样本数在原分析函数中再次核对。
    def completed(group):
        paths = sorted(p for p in (root / 'artifacts' / group).iterdir() if (p / 'summary.json').exists())
        if not paths:
            raise AssertionError(f'缺少完整采样：{group}')
        return paths[-1]
    source = list(csv.DictReader((evidence / 'resources/source-samples.csv').open(encoding='utf-8-sig')))
    idle_rows, idle = analysis.memory(completed('memory-fixed-idle'), binary)
    idle['Pass'] = idle['StableSamples'] >= 180 and idle['PeakMiB'] <= 150
    active_rows, active = analysis.memory(completed('memory-fixed-active'), binary)
    active['Source'] = analysis.source_check([row for row in active_rows if row['Phase'] == 'stable'], source)
    active['Pass'] = active['StableSamples'] >= 300 and active['PeakMiB'] <= 250 and active['Source']['EightConnectionsThroughout']
    endurance_path = completed('memory-fixed-endurance')
    options = Namespace(endurance=endurance_path, binary=binary, cycles=evidence / 'resources/cycles')
    endurance = analysis.analyze_endurance(options, source)
    rows, _ = analysis.memory(endurance_path, binary)
    first = json.loads((options.cycles / 'window-events.jsonl').read_text(encoding='utf-8-sig').splitlines()[0])
    assert analysis.timestamp(first['Utc']) >= next(row['time'] for row in rows if row['Phase'] == 'stable')
    baseline = analysis.read_json(root / 'artifacts/download-v1/08-acceptance/endurance-analysis.json')
    result = {'Idle': idle, 'Active': active, 'Endurance': endurance, 'Baseline': baseline,
              'Pass': idle['Pass'] and active['Pass'] and endurance['Pass'], 'thresholdsUnchanged': True,
              'WarmupVerifiedAgainstCurrentProcess': True}
    (evidence / 'independent-analysis.json').write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps(result, ensure_ascii=False, indent=2))
    raise SystemExit(0 if result['Pass'] else 1)


if __name__ == '__main__':
    main()
