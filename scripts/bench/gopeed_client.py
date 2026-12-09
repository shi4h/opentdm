"""通过 Gopeed Web 的 REST 接口创建下载并轮询到完成，打印与 run.sh 一致的结果行。"""
import json
import sys
import time
import urllib.request

port, url, work, conns, size, scenario = sys.argv[1:7]
base = f"http://127.0.0.1:{port}/api/v1"


def call(method, path, body=None):
    request = urllib.request.Request(
        base + path,
        method=method,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


started = time.time()
created = call("POST", "/tasks", {"req": {"url": url}, "opt": {"name": "gopeed.bin", "path": work, "extra": {"connections": int(conns)}}})
task_id = created["data"]
while True:
    task = call("GET", f"/tasks/{task_id}")["data"]
    if task["status"] in ("done", "error"):
        break
    time.sleep(0.2)
elapsed = time.time() - started
print(f"RESULT scenario={scenario} tool=gopeed connections={conns} status={task['status']} seconds={elapsed:.2f} MBps={int(size) / elapsed:.2f}")
