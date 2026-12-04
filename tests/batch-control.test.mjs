import test from 'node:test';
import assert from 'node:assert/strict';
import { createControlSelection, createControlRunner, applicable, removalConfirmation } from '../frontend/control-model.js';
import { matchesFilter, listSummary } from '../frontend/list-model.js';
import { taskState } from '../frontend/format.js';

test('勾选按身份跨刷新保留，全选仅改变可见项，消失记录被清除', () => {
  const selection = createControlSelection();
  const tasks = [{ id: 'a', state: 'paused' }, { id: 'b', state: 'completed' }, { id: 'c', state: 'paused' }];
  selection.toggle('b'); selection.selectVisible(tasks, '已暂停', true);
  assert.deepEqual(selection.visible(tasks, '已暂停').map(task => task.id), ['a', 'c']);
  selection.reconcile([...tasks].reverse());
  assert.equal(selection.size, 3);
  selection.selectVisible(tasks, '已暂停', false);
  assert.deepEqual(selection.visible(tasks, '全部任务').map(task => task.id), ['b']);
  selection.reconcile(tasks.filter(task => task.id !== 'b'));
  assert.equal(selection.size, 0);
});

test('点击固定目标，迟到乱序回执仍归原批，重复调用不扩大请求', async () => {
  let finish;
  const calls = [];
  const runner = createControlRunner(request => { calls.push(request); return new Promise(resolve => { finish = resolve; }); });
  const targets = [{ id: 'a', filename: '原文件' }, { id: 'b', filename: '已完成文件' }];
  const waiting = runner.run('Pause', targets);
  targets[0].id = 'changed'; targets[0].filename = '新焦点'; targets.push({ id: 'hidden' });
  assert.equal(await runner.run('Retry', targets), null);
  finish({ items: [{ id: 'b', error: '不适用' }, { id: 'a', notice: '已暂停' }] });
  const result = await waiting;
  assert.deepEqual(calls, [{ action: 'Pause', ids: ['a', 'b'] }]);
  assert.deepEqual(result.items.map(item => item.id), ['a', 'b']);
  assert.equal(result.items[0].filename, '原文件');
  assert.equal(result.items[1].error, '不适用');
  assert.equal(runner.busy, false);
});

test('不完整或重复回执明确为未知，不能把缺失任务伪报成功', async () => {
  for (const items of [[{ id: 'a' }], [{ id: 'a' }, { id: 'a' }], [{ id: 'a' }, { id: 'other' }]]) {
    const runner = createControlRunner(async () => ({ items }));
    const result = await runner.run('Resume', [{ id: 'a' }, { id: 'b' }]);
    assert.match(result.error, /未能确认/);
    assert.deepEqual(result.items, []);
  }
});

test('按钮适用性覆盖混合状态、自动退避和正在校验任务', () => {
  assert.equal(applicable({ state: 'downloading', retry: { waiting: 1 } }, 'Pause'), true);
  assert.equal(applicable({ state: 'queued' }, 'Pause'), true);
  for (const state of ['paused', 'completed', 'finalizing', 'failed']) assert.equal(applicable({ state }, 'Pause'), false);
  assert.equal(applicable({ state: 'paused' }, 'Resume'), true);
  assert.equal(applicable({ state: 'failed' }, 'Retry'), true);
  assert.equal(applicable({ state: 'paused', operation: 'checking' }, 'Resume'), false);
});

test('删除确认固定名称与身份，取消前不执行，后续勾选和状态变化不扩大范围', () => {
  const targets = [{ id: 'a', filename: '保留文件', state: 'completed' }, { id: 'b', filename: '未完成', state: 'paused' }];
  const confirmation = removalConfirmation(targets);
  targets[0].id = 'changed'; targets[1].state = 'completed'; targets.push({ id: 'new' });
  assert.deepEqual(confirmation.targets.map(task => task.id), ['a', 'b']);
  assert.equal(confirmation.unfinished, 1);
  assert.equal(confirmation.targets[0].filename, '保留文件');
});

test('清理失败可重试删除但不能恢复，计数和文案不会把它伪装成已完成', () => {
  const failed = { id: 'pending', state: 'completed', removing: true, operation: 'removeFailed' };
  assert.equal(applicable(failed, 'Remove'), true);
  for (const action of ['Resume', 'Retry', 'Pause']) assert.equal(applicable(failed, action), false);
  assert.equal(matchesFilter(failed, '失败'), true);
  assert.equal(matchesFilter(failed, '已完成'), false);
  assert.equal(listSummary([failed]).counts['失败'], 1);
  assert.equal(listSummary([failed]).counts['已完成'], 0);
  assert.equal(taskState(failed), '删除未完成');
  assert.equal(applicable({ ...failed, operation: 'removing' }, 'Remove'), false);
});
