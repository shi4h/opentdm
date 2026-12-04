import test from 'node:test';
import assert from 'node:assert/strict';
import { createDetailRefresh } from '../frontend/detail-refresh.js';

// 未接入或空选择时只读取一次；后续选择事件仍可主动唤醒，不能建立永久空轮询。
test('空态可以停止计时，选择变化仍会读取最新详情', async () => {
  let scheduled = 0; let reads = 0;
  const controller = createDetailRefresh({ read: async () => { reads++; return { revision: reads, task: null }; },
    render: () => {}, onError: assert.fail, shouldPoll: () => false, delay: () => 500,
    schedule: () => scheduled++, cancel: () => {} });
  await controller.refresh();
  assert.equal(reads, 1); assert.equal(scheduled, 0);
  controller.select({ id: '', revision: 2 });
  await Promise.resolve();
  assert.equal(reads, 2); assert.equal(scheduled, 0);
  controller.dispose();
});

// harness 用可控延迟响应与计时队列重现窗口竞态，不依赖实际网络速度或固定等待。
function harness() {
  const calls = [];
  const renders = [];
  const timers = new Map();
  let errors = 0;
  let nextID = 0;
  const controller = createDetailRefresh({
    read: () => new Promise((resolve, reject) => calls.push({ resolve, reject })),
    render: task => renders.push(task), onError: () => errors++, delay: () => 500,
    schedule: callback => { const id = ++nextID; timers.set(id, callback); return id; },
    cancel: id => timers.delete(id),
  });
  // 消耗单个计时器后才执行回调，语义与浏览器单次 timeout 相同。
  function next() {
    const [id, callback] = timers.entries().next().value;
    timers.delete(id);
    return callback();
  }
  return { controller, calls, renders, timers, next, errors: () => errors };
}

// 迟到的 A 响应不能覆盖 B，也不能在快速 A→B→A 后被误认为最新的 A。
test('任务切换丢弃迟到响应，包括重新选择同一任务', async () => {
  const h = harness();
  const initial = h.controller.refresh();
  h.controller.select({ id: 'B', revision: 2 });
  h.controller.select({ id: 'A', revision: 3 });
  h.calls[0].resolve({ revision: 1, task: { id: 'A', downloaded: 1 } });
  await initial;
  assert.deepEqual(h.renders, [null, null]);
  assert.equal(h.timers.size, 1);
  const latest = h.next();
  h.calls[1].resolve({ revision: 3, task: { id: 'A', downloaded: 100 } });
  await latest;
  assert.deepEqual(h.renders.at(-1), { id: 'A', downloaded: 100 });
  h.controller.dispose();
  assert.equal(h.timers.size, 0);
});

// 原生关闭时请求可能仍在途；无论成功还是报错，旧页面都不能再写 DOM 或恢复轮询。
test('关闭后忽略在途结果和错误，反复清理保持幂等', async () => {
  for (const failure of [false, true]) {
    const h = harness();
    const pending = h.controller.refresh();
    h.controller.dispose();
    h.controller.dispose();
    if (failure) h.calls[0].reject(new Error('模拟断开'));
    else h.calls[0].resolve({ revision: 1, task: { id: 'A' } });
    await pending;
    h.controller.select({ id: 'B', revision: 2 });
    await h.controller.refresh();
    assert.equal(h.renders.length, 0);
    assert.equal(h.errors(), 0);
    assert.equal(h.timers.size, 0);
    assert.equal(h.calls.length, 1);
  }
});

// 连续操作共享在途请求，完成后仅有一个计时器；不存在每次点击增加一条循环的泄漏。
test('密集刷新请求合并为一条计时链，空任务清除旧内容', async () => {
  const h = harness();
  const first = h.controller.refresh();
  for (let i = 0; i < 20; i++) await h.controller.refresh();
  assert.equal(h.calls.length, 1);
  h.calls[0].resolve({ revision: 0, task: null });
  await first;
  assert.deepEqual(h.renders, [null]);
  assert.equal(h.timers.size, 1);
  h.controller.dispose();
});
