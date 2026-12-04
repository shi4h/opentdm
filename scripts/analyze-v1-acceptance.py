"""联合复算一期原始证据，保留首次失败和中止诊断，不将缺失验收自动标记通过。"""
import csv
import importlib.util
import json
import statistics
import os
from argparse import Namespace
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EVIDENCE = ROOT / 'artifacts/download-v1/08-acceptance'
spec = importlib.util.spec_from_file_location('acceptance_analysis', Path(__file__).with_name('analyze-acceptance.py'))
analysis = importlib.util.module_from_spec(spec)
spec.loader.exec_module(analysis)


def completed_runs(group):
    """只返回完成全部采样并写出汇总的目录；中止的两轮耐久证据不能参与通过判定。"""
    return sorted(p for p in (ROOT / 'artifacts' / group).iterdir() if p.is_dir() and (p / 'summary.json').exists())


def source_rows(name):
    """每轮来源单独读取，避免把重启后的累计字节重置拼接成连续吞吐量。"""
    return list(csv.DictReader((EVIDENCE / name / 'source-samples.csv').open(encoding='utf-8-sig')))


def measured(directory, binary):
    """逐进程复算内存与 CPU 增量；身份由 PID 和创建时间共同确定。"""
    samples, result = analysis.memory(directory, binary)
    previous, deltas = {}, {}
    for row in csv.DictReader((directory / 'processes.csv').open(encoding='utf-8-sig')):
        identity = row['PID'], row['CreatedUtc']
        cpu = float(row['CpuSeconds'])
        if identity in previous:
            deltas[row['Sample']] = deltas.get(row['Sample'], 0) + max(0, cpu - previous[identity])
        previous[identity] = cpu
    for row in samples:
        assert abs(float(row['CpuSecondsDelta']) - deltas.get(row['Sample'], 0)) < 1e-6
    stable = [row for row in samples if row['Phase'] == 'stable']
    elapsed = stable[-1]['time'] - stable[0]['time']
    result.update({'CpuSingleCorePercent': sum(deltas.get(row['Sample'], 0) for row in stable[1:]) / elapsed * 100,
                   'Directory': str(directory.relative_to(ROOT))})
    return samples, result


def plot(endurance, result):
    """使用标准绘图库输出独立趋势图，所有峰值保留，预算线和预热阶段明确显示。"""
    os.environ.setdefault('MPLCONFIGDIR', str(ROOT / '.cache/matplotlib'))
    import matplotlib
    matplotlib.use('Agg')
    import matplotlib.pyplot as plt
    from matplotlib.font_manager import FontProperties
    font = FontProperties(fname='C:/Windows/Fonts/msyh.ttc')
    rows = list(csv.DictReader((endurance / 'samples.csv').open(encoding='utf-8-sig')))
    x = [float(row['ElapsedSeconds']) / 60 for row in rows]
    y = [float(row['PrivateMiB']) for row in rows]
    fig, axes = plt.subplots(2, 1, figsize=(11, 8), layout='constrained')
    axes[0].plot(x, y, color='#2364b4', linewidth=1.1)
    axes[0].axhline(250, color='#a22c23', linestyle='--', label='八路与详情预算 250 MiB')
    axes[0].axvspan(0, 1, color='#dce1e8', alpha=.7, label='60 秒预热')
    axes[0].set_xlabel('运行时间（分钟）', fontproperties=font)
    axes[0].set_ylabel('完整进程组私有提交（MiB）', fontproperties=font)
    axes[0].set_title('八路下载：30 次详情窗口开关', fontproperties=font)
    axes[0].set_ylim(0, max(270, max(y) * 1.05))
    axes[0].legend(prop=font, loc='lower right')
    cases = result['ShortCases']
    axes[1].bar([str(row['Connections']) for row in cases], [row['ThroughputKiBps'] for row in cases], color='#2364b4')
    axes[1].set_xlabel('配置并发数（实际活动数均已由来源核对）', fontproperties=font)
    axes[1].set_ylabel('受控来源吞吐量（KiB/s）', fontproperties=font)
    axes[1].set_title('同源每请求限速 16 KiB/s；不代表公网提速保证', fontproperties=font)
    for ax in axes:
        ax.grid(axis='y', alpha=.2)
        ax.set_axisbelow(True)
    fig.savefig(EVIDENCE / 'resource-trends.png', dpi=160)
    plt.close(fig)


def main():
    """仅在所有原始采样完成后生成结果；真实受限账户和未测 DPI 保持未执行。"""
    qa, release = ROOT / 'build/bin/OpenTDM-v1-08-qa.exe', ROOT / 'build/bin/OpenTDM-v1-08.exe'
    result = {'ReleaseIdle': [], 'ShortCases': [], 'FirstQAIdleFailure': analysis.read_json(EVIDENCE / 'idle-budget-first.json')}
    for directory in completed_runs('v1-08-release-idle'):
        _, summary = measured(directory, release)
        summary['Pass'] = summary['StableSamples'] >= 180 and summary['PeakMiB'] <= 150
        result['ReleaseIdle'].append(summary)
    _, repeat = measured(completed_runs('v1-08-qa-idle-repeat')[-1], qa)
    repeat['Pass'] = repeat['StableSamples'] >= 180 and repeat['PeakMiB'] <= 150
    result['RepeatedQAIdle'] = repeat
    active = completed_runs('v1-08-active')[-1]
    samples, summary = measured(active, qa)
    summary['Source'] = analysis.source_check([row for row in samples if row['Phase'] == 'stable'], source_rows('resources-no-warmup'))
    summary['Pass'] = summary['StableSamples'] >= 300 and summary['PeakMiB'] <= 250 and summary['Source']['EightConnectionsThroughout']
    result['Active8'] = summary
    endurance = completed_runs('v1-08-endurance')[-1]
    result['Endurance'] = analysis.analyze_endurance(Namespace(endurance=endurance, binary=qa, cycles=EVIDENCE/'resources/cycles'), source_rows('resources'))
    # 首次正式窗口事件必须晚于本轮稳定期起点；旧运行样本不能充当当前实例的预热证据。
    rows, _ = measured(endurance, qa)
    first_event = json.loads((EVIDENCE/'resources/cycles/window-events.jsonl').read_text(encoding='utf-8-sig').splitlines()[0])
    stable_start = next(row['time'] for row in rows if row['Phase'] == 'stable')
    assert analysis.timestamp(first_event['Utc']) >= stable_start
    result['Endurance']['WarmupVerifiedAgainstCurrentProcess'] = True
    for count in [1, 8, 16, 32]:
        samples, summary = measured(completed_runs(f'v1-08-short-{count}')[-1], qa)
        source = analysis.source_check([row for row in samples if row['Phase'] == 'stable'], source_rows('short-resources'))
        assert source['ActualConnections'] == [count]
        paused = analysis.read_json(EVIDENCE / f'short-{count}/paused.json')
        summary.update({'Connections': count, 'Source': source, 'ThroughputKiBps': source['BytesPerSecond']/1024,
                        'PauseAndDetailsReadMs': paused['pauseMs'], 'TaskFailed': bool(paused['task']['error'])})
        result['ShortCases'].append(summary)
    result['LargeFile'] = analysis.read_json(EVIDENCE / 'large/independent-analysis.json')
    result['PublicHF'] = analysis.read_json(EVIDENCE / 'public-hf.json')
    result['FirstQASpikeCauseConfirmed'] = False
    result['RestrictedHFExecuted'] = False
    result['FullDPIMatrixCompleted'] = all((EVIDENCE/f'ui-{scale}/verification.json').exists() for scale in [100, 125, 150])
    result['UI'] = {str(scale): analysis.read_json(EVIDENCE/f'ui-{scale}/passed.json') if (EVIDENCE/f'ui-{scale}/verification.json').exists() else {'executed': False} for scale in [100, 125, 150]}
    (EVIDENCE/'independent-analysis.json').write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
    plot(endurance, result)
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
