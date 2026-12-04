import test from 'node:test';
import assert from 'node:assert/strict';
import { listSummary, matchesFilter, visibleSelection } from '../frontend/list-model.js';

// 混合状态包含排队与完成处理，并故意保留旧速度，确保底部不累计已停止传输的历史读数。
test('分类与全局计数一致，总速度只累计真实传输任务', () => {
  const tasks = ['queued', 'downloading', 'finalizing', 'paused', 'completed', 'failed', 'downloading'].map((state, id) => ({ id: String(id), state, speed: 100 }));
  const result = listSummary(tasks);
  assert.deepEqual(result, { counts: { '全部任务': 7, '下载中': 4, '已暂停': 1, '已完成': 1, '失败': 1 }, speed: 200 });
  for (const [filter, count] of Object.entries(result.counts)) assert.equal(tasks.filter(task => matchesFilter(task, filter)).length, count);
  assert.equal(listSummary([]).speed, 0);
  assert.equal(listSummary([]).counts['全部任务'], 0);
});

// 选择身份不随分类改变；隐藏时不可操作，返回原分类后恢复，状态变化后按新事实决定可见性。
test('筛选保留选择身份但禁止操作隐藏任务', () => {
  const tasks = [{ id: 'a', state: 'downloading', speed: 80 }, { id: 'b', state: 'completed', speed: 0 }];
  assert.equal(visibleSelection(tasks, '下载中', 'a'), tasks[0]);
  assert.equal(visibleSelection(tasks, '已完成', 'a'), undefined);
  assert.equal(visibleSelection(tasks, '全部任务', 'a'), tasks[0]);
  tasks[0] = { ...tasks[0], state: 'completed', speed: 0 };
  assert.equal(visibleSelection(tasks, '下载中', 'a'), undefined);
  assert.equal(visibleSelection(tasks, '已完成', 'a'), tasks[0]);
  assert.equal(listSummary(tasks).counts['已完成'], 2);
  assert.equal(visibleSelection(tasks, '全部任务', 'unknown'), undefined);
});
