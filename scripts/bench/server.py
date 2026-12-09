"""吞吐基准用本地 HTTP 服务：支持 Range，可限制每连接速率，并让每 N 个连接中的一个变慢。"""
import argparse
import asyncio
import re

PARSER = argparse.ArgumentParser()
PARSER.add_argument("--port", type=int, default=18080)
PARSER.add_argument("--size-mib", type=int, default=256)
PARSER.add_argument("--rate-mbps", type=float, default=8.0, help="每连接上限，MB/s；0 为不限")
PARSER.add_argument("--slow-every", type=int, default=0, help="每 N 个连接有一个变慢；0 为不变慢")
PARSER.add_argument("--slow-mbps", type=float, default=0.5)
ARGS = PARSER.parse_args()
SIZE = ARGS.size_mib * 1024 * 1024
BLOCK = bytes((n * 7) % 251 for n in range(64 * 1024))
counter = 0


def content(start, end):
    """按绝对偏移生成确定内容，使各工具下载结果可以逐字节核对。"""
    out = bytearray()
    position = start
    while position < end:
        offset = position % len(BLOCK)
        take = min(len(BLOCK) - offset, end - position)
        out += BLOCK[offset : offset + take]
        position += take
    return bytes(out)


async def handle(reader, writer):
    global counter
    counter += 1
    index = counter
    try:
        head = await reader.readuntil(b"\r\n\r\n")
        text = head.decode("latin1")
        match = re.search(r"(?im)^range:\s*bytes=(\d+)-(\d*)", text)
        method = text.split(" ", 1)[0]
        if match:
            start = int(match.group(1))
            end = min(int(match.group(2)) + 1, SIZE) if match.group(2) else SIZE
            status = "206 Partial Content"
        else:
            start, end, status = 0, SIZE, "200 OK"
        headers = f"HTTP/1.1 {status}\r\nETag: \"bench-v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\nContent-Length: {end - start}\r\n"
        if status.startswith("206"):
            headers += f"Content-Range: bytes {start}-{end - 1}/{SIZE}\r\n"
        writer.write((headers + "\r\n").encode())
        if method == "HEAD":
            await writer.drain()
            return
        rate = ARGS.rate_mbps
        if ARGS.slow_every and index % ARGS.slow_every == 0 and end - start > 1:
            rate = ARGS.slow_mbps
        chunk = 64 * 1024
        position = start
        tick = asyncio.get_running_loop().time()
        while position < end:
            take = min(chunk, end - position)
            writer.write(content(position, position + take))
            await writer.drain()
            position += take
            if rate > 0:
                tick += take / (rate * 1024 * 1024)
                delay = tick - asyncio.get_running_loop().time()
                if delay > 0:
                    await asyncio.sleep(delay)
    except (asyncio.IncompleteReadError, ConnectionError):
        pass
    finally:
        writer.close()


async def main():
    server = await asyncio.start_server(handle, "127.0.0.1", ARGS.port, backlog=256)
    async with server:
        await server.serve_forever()


asyncio.run(main())
