"""按同一窗口状态定位私有提交增量所属进程；只读证据，不触发浏览器回收。"""

import argparse
import bisect
import csv
import json
import statistics
from collections import defaultdict
from datetime import datetime
from pathlib import Path


def stamp(value):
    """将原生窗口和内存采样的 UTC 转为共同时间轴，避免按行数错误对齐。"""
    return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()


def main():
    """比较最初及最近五分钟关闭阶段，按 PID 和创建时间区分进程生命周期。"""
    parser = argparse.ArgumentParser()
    parser.add_argument("--memory", type=Path, required=True)
    parser.add_argument("--cycles", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    options = parser.parse_args()
    events = [json.loads(line) for line in (options.cycles / "window-events.jsonl").read_text(encoding="utf-8-sig").splitlines()]
    samples = list(csv.DictReader((options.memory / "samples.csv").open(encoding="utf-8-sig")))
    boundaries = [stamp(event["Utc"]) for event in events]
    start, end = boundaries[0], stamp(samples[-1]["TimestampUtc"])
    assert end - start >= 600, "至少需要两个不重叠的五分钟区间"
    selected = {}
    for row in samples:
        when = stamp(row["TimestampUtc"])
        index = bisect.bisect_right(boundaries, when) - 1
        # 排除加载/释放前五秒，只比较真实关闭状态；完整预算仍由正式分析脚本计算。
        if index < 0 or events[index]["Phase"] != "closed" or when - boundaries[index] < 5:
            continue
        if when < start + 300:
            selected[row["Sample"]] = "first"
        elif when > end - 300:
            selected[row["Sample"]] = "last"
    values, roles = defaultdict(lambda: defaultdict(list)), {}
    for row in csv.DictReader((options.memory / "processes.csv").open(encoding="utf-8-sig")):
        phase = selected.get(row["Sample"])
        if not phase:
            continue
        identity = row["PID"] + ":" + row["CreatedUtc"]
        values[identity][phase].append(int(row["PrivateBytes"]) / 1048576)
        # 命令行仅用于识别浏览器角色，报告不复制包含本机路径的整条参数。
        command = row["CommandLine"]
        role = next((part.removeprefix("--type=") for part in command.split() if part.startswith("--type=")), row["Name"])
        roles[identity] = role
    result = []
    for identity, groups in values.items():
        if not groups["first"] or not groups["last"]:
            continue
        first, last = statistics.median(groups["first"]), statistics.median(groups["last"])
        result.append({"Identity": identity, "Role": roles[identity], "FirstMiB": first, "LastMiB": last, "DeltaMiB": last-first})
    report = {"ObservedSeconds": end-start, "Preliminary": not (options.cycles / "window-summary.json").exists(),
              "Processes": sorted(result, key=lambda row: row["DeltaMiB"], reverse=True)}
    options.output.write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
