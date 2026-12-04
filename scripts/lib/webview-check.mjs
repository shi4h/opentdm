import { once } from 'node:events';
import { setTimeout as delay } from 'node:timers/promises';

/** 只等待可观察状态，固定超时避免失败后无限挂起。 */
export async function waitFor(read, description) {
  const deadline = Date.now() + 15000;
  while (Date.now() < deadline) {
    const value = await read();
    if (value) return value;
    await delay(100);
  }
  throw new Error(`等待失败：${description}`);
}

/** 连接本次测试 WebView2 页面，命令超时和连接关闭均回收等待者。 */
export async function connectPage(page) {
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await once(socket, 'open');
  let nextId = 0;
  const pending = new Map();
  socket.addEventListener('message', event => {
    const message = JSON.parse(event.data);
    const request = pending.get(message.id);
    if (!request) return;
    pending.delete(message.id); clearTimeout(request.timer);
    if (message.error) request.reject(new Error(JSON.stringify(message.error)));
    else request.resolve(message.result);
  });
  // 页面退出时立即终止尚未返回的命令，避免每个关闭请求再等完整超时。
  socket.addEventListener('close', () => {
    for (const item of pending.values()) { clearTimeout(item.timer); item.reject(new Error('页面调试连接已关闭')); }
    pending.clear();
  });
  /** 只向选中的本地调试页发送协议命令，不接管系统键盘或鼠标。 */
  function command(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = ++nextId;
      const timer = setTimeout(() => { pending.delete(id); reject(new Error(`调试超时：${method}`)); }, 5000);
      pending.set(id, { resolve, reject, timer });
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  /** 页面异常必须使验证失败，不能把缺失返回值当作业务成功。 */
  async function evaluate(expression) {
    const response = await command('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (response.exceptionDetails) throw new Error(JSON.stringify(response.exceptionDetails));
    return response.result.value;
  }
  return { command, evaluate, close: () => socket.close() };
}
