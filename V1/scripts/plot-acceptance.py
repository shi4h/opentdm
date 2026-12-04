"""从原始证据绘制可独立保存的内存、连接及吞吐量图，避免界面截图代替资源曲线。"""

import argparse
import bisect
import csv
import json
import os
from datetime import datetime
from pathlib import Path

# Matplotlib 字体索引缓存归属项目，不在用户全局配置目录写入工具缓存。
os.environ["MPLCONFIGDIR"] = str(Path(__file__).resolve().parents[1] / ".cache/matplotlib")
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
from matplotlib.font_manager import FontProperties


def stamp(value):
    """将两种采样器的 UTC 格式转换成同一时间轴，不以行号假定秒数。"""
    return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()


def load_evidence(options):
    """只展示正式循环的实际时段，保留短暂加载样本并从源端记录计算吞吐。"""
    events = [json.loads(line) for line in (options.cycles / "window-events.jsonl").read_text(encoding="utf-8-sig").splitlines()]
    summary = json.loads((options.cycles / "window-summary.json").read_text(encoding="utf-8-sig"))
    start, end = stamp(summary["StartedUtc"]), stamp(summary["EndedUtc"])
    boundaries = [stamp(event["Utc"]) for event in events]
    memory = []
    for row in csv.DictReader((options.memory / "samples.csv").open(encoding="utf-8-sig")):
        when = stamp(row["TimestampUtc"])
        if boundaries[0] <= when < end:
            index = bisect.bisect_right(boundaries,when) - 1
            phase = "加载/释放" if when-boundaries[index] < 5 else "详情打开" if events[index]["Phase"] == "open" else "详情关闭"
            memory.append(((when-start)/60,float(row["PrivateMiB"]),phase))
    # 源端累计发送量与实际采样时间计算速率，不用产品显示的预计速度绘图。
    source, previous = [], None
    for row in csv.DictReader(options.source.open(encoding="utf-8-sig")):
        when, sent = stamp(row["utc"]), int(row["sent"])
        if previous and start <= when < end:
            source.append(((when-start)/60,int(row["active"]),(sent-previous[1])/(when-previous[0])/1024))
        previous = (when,sent)
    return memory, source


def main():
    """生成中文三联图和 SVG，固定预算线，完整保留峰值，不裁去未达标数据。"""
    parser=argparse.ArgumentParser()
    parser.add_argument("--memory",type=Path,required=True)
    parser.add_argument("--cycles",type=Path,required=True)
    parser.add_argument("--source",type=Path,required=True)
    parser.add_argument("--output",type=Path,required=True)
    options=parser.parse_args()
    memory,source=load_evidence(options)
    font=FontProperties(fname="C:/Windows/Fonts/msyh.ttc")
    plt.rcParams.update({"axes.spines.top":False,"axes.spines.right":False,"axes.unicode_minus":False})
    figure,axes=plt.subplots(3,1,figsize=(11,8),sharex=True,gridspec_kw={"height_ratios":[3,1,1.4]},layout="constrained")
    for phase,color in [("详情打开","#2364b4"),("详情关闭","#24775a"),("加载/释放","#8b919a")]:
        points=[row for row in memory if row[2]==phase]
        axes[0].scatter([row[0] for row in points],[row[1] for row in points],s=5,color=color,label=phase,rasterized=True)
    axes[0].axhline(250,color="#a22c23",linestyle="--",linewidth=1,label="活动预算 250 MiB")
    axes[0].set_ylabel("进程组私有提交（MiB）",fontproperties=font)
    axes[0].set_title("OpenTDM：30 分钟真实下载与详情开关",fontproperties=font,fontsize=16,loc="left")
    axes[0].legend(prop=font,ncol=4,loc="lower right",frameon=False)
    axes[1].step([row[0] for row in source],[row[1] for row in source],color="#2364b4",where="post")
    axes[1].set_ylim(0,9)
    axes[1].set_ylabel("源端正文连接",fontproperties=font)
    axes[2].plot([row[0] for row in source],[row[2] for row in source],color="#24775a",linewidth=0.8)
    axes[2].set_ylabel("源端发送速率（KiB/s）",fontproperties=font)
    axes[2].set_xlabel("正式循环开始后的分钟数",fontproperties=font)
    for axis in axes:
        axis.grid(axis="y",alpha=0.18)
        axis.set_xlim(0,30)
    options.output.parent.mkdir(parents=True,exist_ok=True)
    figure.savefig(options.output.with_suffix(".png"),dpi=160)
    figure.savefig(options.output.with_suffix(".svg"))
    plt.close(figure)


if __name__ == "__main__":
    main()
