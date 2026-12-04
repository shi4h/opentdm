import test from 'node:test';
import assert from 'node:assert/strict';
import { createListRefresh } from '../frontend/list-refresh.js';

// harness 用可控的绑定回执和推送顺序模拟真实双通道竞态，不依赖墙钟等待。
function harness() {
  const calls = [], views = [], timers = new Map();
  let errors = 0, next = 0;
  const feed = createListRefresh({
    read: () => new Promise((resolve, reject) => calls.push({ resolve, reject })),
    render: view => views.push(view), onError: () => errors++,
    schedule: callback => { timers.set(++next, callback); return next; },
    cancel: id => timers.delete(id),
  });
  // nextTimer 先移除一次计时器，模拟浏览器执行回调后不会保留旧任务。
  function nextTimer() {
    const [id, callback] = timers.entries().next().value;
    timers.delete(id);
    return callback();
  }
  return { feed, calls, views, timers, nextTimer, errors: () => errors };
}

test('推送先到时旧读取和旧事件不能回退任务；正常进度没有额外绑定轮询', async () => {
  const h = harness();
  const initial = h.feed.refresh();
  h.feed.accept({ revision: 2, view: { downloaded: 200 } });
  h.calls[0].resolve({ revision: 1, view: { downloaded: 100 } });
  await initial;
  h.feed.accept({ revision: 1, view: { downloaded: 100 } });
  assert.deepEqual(h.views, [{ downloaded: 200 }]);
  assert.equal(h.timers.size, 0);
  assert.equal(h.calls.length, 1);
});

test('失败读取只保留一条恢复链，后续真实推送消除错误重试', async () => {
  const h = harness();
  const first = h.feed.refresh();
  h.calls[0].reject(new Error('模拟绑定失败'));
  await first;
  assert.equal(h.errors(), 1);
  assert.equal(h.timers.size, 1);
  const retry = h.nextTimer();
  h.feed.accept({ revision: 3, view: { state: 'completed' } });
  h.calls[1].reject(new Error('迟到失败'));
  await retry;
  assert.equal(h.errors(), 1);
  assert.equal(h.timers.size, 0);
  assert.equal(h.views.at(-1).state, 'completed');
});

test('连续操作合并读取，销毁后不处理迟到回执或重新启动计时器', async () => {
  const h = harness();
  const first = h.feed.refresh();
  for (let i = 0; i < 20; i++) await h.feed.refresh();
  h.calls[0].resolve({ revision: 1, view: { state: 'downloading' } });
  await first;
  assert.equal(h.calls.length, 1);
  assert.equal(h.timers.size, 1);
  const next = h.nextTimer();
  h.feed.dispose();
  h.feed.dispose();
  h.calls[1].resolve({ revision: 2, view: { state: 'paused' } });
  await next;
  h.feed.accept({ revision: 3, view: { state: 'failed' } });
  await h.feed.refresh();
  assert.equal(h.views.length, 1);
  assert.equal(h.calls.length, 2);
  assert.equal(h.timers.size, 0);
});
