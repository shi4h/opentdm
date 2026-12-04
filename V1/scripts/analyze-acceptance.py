"""独立复算最终验收原始数据，按实际窗口阶段比较趋势，不修改任何采样记录。"""

import argparse
import bisect
import csv
import hashlib
import json
import statistics
from collections import defaultdict
from datetime import datetime
from pathlib import Path


def timestamp(value):
    """统一解析 PowerShell 与 Python 的 UTC 时间，用真实时间对齐独立采样器。"""
    return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()


def read_json(path):
    """允许 PowerShell 的 UTF-8 BOM，证据内容不做容错补全，缺失字段应使验收失败。"""
    return json.loads(path.read_text(encoding="utf-8-sig"))


def memory(directory, binary):
    """从逐进程原始字节重算样本与成员数，核对被测 EXE 身份及完整采样数量。"""
    metadata = read_json(directory / "environment.json")
    samples = list(csv.DictReader((directory / "samples.csv").open(encoding="utf-8-sig")))
    totals, counts = defaultdict(int), defaultdict(int)
    for row in csv.DictReader((directory / "processes.csv").open(encoding="utf-8-sig")):
        totals[row["Sample"]] += int(row["PrivateBytes"])
        counts[row["Sample"]] += 1
    # 不信任预生成汇总；任意缺少进程、样本或二进制变化都立即停止结论生成。
    assert hashlib.sha256(binary.read_bytes()).hexdigest().upper() == metadata["SHA256"]
    assert len(samples) == metadata["DurationSeconds"]
    for row in samples:
        assert totals[row["Sample"]] / 1048576 == float(row["PrivateMiB"])
        assert counts[row["Sample"]] == int(row["ProcessCount"])
        row["time"], row["memory"] = timestamp(row["TimestampUtc"]), float(row["PrivateMiB"])
    stable = [row["memory"] for row in samples if row["Phase"] == "stable"]
    return samples, {"SHA256": metadata["SHA256"], "Samples": len(samples), "StableSamples": len(stable),
                     "MedianMiB": statistics.median(stable), "PeakMiB": max(stable),
                     "ProcessCounts": sorted(set(counts.values())), "RawSumsMatch": True}


def source_check(samples, source):
    """按不晚于内存样本的最近源端采样核对实际连接，拒绝陈旧或非八路的数据。"""
    times = [timestamp(row["utc"]) for row in source]
    selected = []
    for sample in samples:
        index = bisect.bisect_right(times, sample["time"]) - 1
        assert index >= 0 and 0 <= sample["time"] - times[index] < 1.6
        selected.append(source[index])
    active = sorted(set(int(row["active"]) for row in selected))
    duration = timestamp(selected[-1]["utc"]) - timestamp(selected[0]["utc"])
    sent = int(selected[-1]["sent"]) - int(selected[0]["sent"])
    return {"ActualConnections": active, "EightConnectionsThroughout": active == [8],
            "BytesSent": sent, "BytesPerSecond": sent / duration}


def phase_trend(samples, start, phase):
    """同一窗口阶段分别比较首末五分钟中位值，并计算全段线性趋势；切换后五秒单列。"""
    rows = [row for row in samples if row["windowPhase"] == phase and row["phaseAge"] >= 5]
    first = [row["memory"] for row in rows if row["time"] - start < 300]
    last = [row["memory"] for row in rows if row["time"] - start >= 1500]
    assert first and last
    x, y = [(row["time"] - start) / 60 for row in rows], [row["memory"] for row in rows]
    x_mean, y_mean = statistics.mean(x), statistics.mean(y)
    slope = sum((a-x_mean)*(b-y_mean) for a,b in zip(x,y)) / sum((a-x_mean)**2 for a in x)
    delta = statistics.median(last) - statistics.median(first)
    return {"Samples": len(rows), "FirstFiveMinutesMedianMiB": statistics.median(first),
            "LastFiveMinutesMedianMiB": statistics.median(last), "DeltaMiB": delta,
            "SlopeMiBPerMinute": slope, "NeedsInvestigation": delta > 10 or slope > 0.5}


def analyze_endurance(options, source):
    """三十次完整原生窗口循环才有效；阶段按真实事件时刻划分，所有样本仍参与硬预算判断。"""
    samples, result = memory(options.endurance, options.binary)
    summary = read_json(options.cycles / "window-summary.json")
    events = [json.loads(line) for line in (options.cycles / "window-events.jsonl").read_text(encoding="utf-8-sig").splitlines()]
    assert summary["Passed"] and summary["Formal"] and summary["Cycles"] == 30 and summary["Elapsed"] >= 1800
    assert len(events) == 60
    for index, event in enumerate(events):
        assert event["Phase"] == ("open" if index % 2 == 0 else "closed")
        assert event["WindowCount"] == (2 if index % 2 == 0 else 1) and event["MainVisible"]
    start, end = timestamp(summary["StartedUtc"]), timestamp(summary["EndedUtc"])
    times = [timestamp(event["Utc"]) for event in events]
    # 允许原生创建/销毁的短暂调度误差；窗口操作明显迟到时不能算作标准三十秒半周期。
    durations = [right-left for left,right in zip(times,times[1:]+[end])]
    schedule_delay = max(event["Elapsed"] - index*30 for index,event in enumerate(events))
    timing_valid = min(durations) >= 28 and max(durations) <= 32 and schedule_delay <= 2
    observed = [row for row in samples if times[0] <= row["time"] < end]
    assert len(observed) >= 1798
    # 开关瞬间单列展示，不能从峰值预算中删掉它们；只在趋势比较时排除短暂加载阶段。
    for row in observed:
        index = bisect.bisect_right(times, row["time"]) - 1
        row["windowPhase"], row["phaseAge"] = events[index]["Phase"], row["time"] - times[index]
    result.update({"ObservedSamples": len(observed), "DurationSeconds": summary["Elapsed"], "Cycles": 30,
                   "MinimumPhaseSeconds": min(durations), "MaximumPhaseSeconds": max(durations),
                   "MaximumScheduleDelaySeconds": schedule_delay, "TimingValid": timing_valid,
                   "AllObservedPeakMiB": max(row["memory"] for row in observed),
                   "TransitionSamples": sum(row["phaseAge"] < 5 for row in observed),
                   "Open": phase_trend(observed,start,"open"), "Closed": phase_trend(observed,start,"closed"),
                   "Source": source_check(observed,source)})
    result["Pass"] = timing_valid and result["AllObservedPeakMiB"] <= 250 and result["Source"]["EightConnectionsThroughout"] and not result["Open"]["NeedsInvestigation"] and not result["Closed"]["NeedsInvestigation"]
    return result


def main():
    """支持先核对活动场景，再在完整耐久证据产生后联合复算；缺证据不输出通过。"""
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, default=Path("build/bin/OpenTDM.exe"))
    parser.add_argument("--active", type=Path, required=True)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--endurance", type=Path)
    parser.add_argument("--cycles", type=Path)
    options = parser.parse_args()
    source = list(csv.DictReader(options.source.open(encoding="utf-8-sig")))
    samples, active = memory(options.active, options.binary)
    active["Source"] = source_check([row for row in samples if row["Phase"] == "stable"], source)
    active["Pass"] = active["StableSamples"] >= 300 and active["PeakMiB"] <= 250 and active["Source"]["EightConnectionsThroughout"]
    result = {"Active": active}
    if options.endurance:
        result["Endurance"] = analyze_endurance(options,source)
    options.output.write_text(json.dumps(result,indent=2),encoding="utf-8")
    print(json.dumps(result,indent=2))


if __name__ == "__main__":
    main()
