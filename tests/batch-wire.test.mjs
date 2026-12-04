import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createDesktopBridge } from '../frontend/bridge/desktop.js';
import { createSubmissionGate } from '../frontend/submission-gate.js';
import { createControlRunner } from '../frontend/control-model.js';
import { createBatchDraft } from '../frontend/batch-model.js';
import * as contracts from '../frontend/bridge/contracts.js';

// 此样本由 Rust 真实服务测试逐字段核对，前后端共享一份形状及混合成功／拒绝语义。
const fixture = JSON.parse(await readFile(new URL('./fixtures/batch-wire.json', import.meta.url), 'utf8'));

test('Rust 批量回执通过桥接及提交闸门，子集位置不会替代原始行号', async () => {
  const bridge = createDesktopBridge({ invoke: async () => structuredClone(fixture.addResult) });
  const gate = createSubmissionGate({ invoke: (_, request) => bridge.addDownloads(request) });
  const result = await gate.send({ method: 'AddBatch', request: fixture.addRequest });
  assert.equal(result.response.accepted, 1); assert.equal(gate.state().uncertain, false);
  const identities = ['batch-contract', 'item-success', 'item-invalid'];
  const draft = createBatchDraft({ text: '\nhttp://127.0.0.1/fixture\n\ninvalid', directory: 'C:/synthetic-downloads', connections: 1, makeID: () => identities.shift() });
  draft.apply(result.response);
  assert.equal(draft.rows()[1].line, 4);
  const retry = draft.correct('item-invalid', { url: 'http://127.0.0.1/fixed' });
  const receipt = { ...fixture.addResult, accepted: 1, rejected: 0, items: [{ ...fixture.addResult.items[0], key: 'item-invalid', index: 0, id: 'task-corrected' }] };
  draft.apply(contracts.batchAddResult(receipt, retry));
  assert.equal(draft.rows()[1].line, 4); assert.equal(draft.request().items.length, 0);
});

test('新增的缺项、重复、额外目标或错误位置都冻结原请求以确认未知回执', async () => {
  const mutations = [value => value.items.pop(), value => { value.items[1] = structuredClone(value.items[0]); }, value => { value.items[1].key = 'extra-key'; }, value => { value.items[0].index = 1; }];
  for (const mutate of mutations) {
    const broken = structuredClone(fixture.addResult); mutate(broken);
    let first = true; const calls = [];
    const bridge = createDesktopBridge({ invoke: async (_, { request }) => { calls.push(structuredClone(request)); if (first) { first = false; return broken; } return fixture.addResult; } });
    const gate = createSubmissionGate({ invoke: (_, request) => bridge.addDownloads(request) });
    assert.equal((await gate.send({ method: 'AddBatch', request: fixture.addRequest })).unknown, true);
    assert.equal(gate.state().uncertain, true);
    assert.equal((await gate.send({ method: 'AddBatch', request: { batchID: 'replacement' } })).response.accepted, 1);
    assert.deepEqual(calls[0], calls[1]);
  }
});

test('Rust 控制回执固定目标并逐项反馈，不完整或额外结果不能变成成功', async () => {
  const targets = fixture.controlRequest.ids.map(id => ({ id, filename: id }));
  const bridge = createDesktopBridge({ invoke: async () => fixture.controlResult });
  const runner = createControlRunner(request => bridge.controlTasks(request));
  const result = await runner.run('Pause', targets);
  assert.equal(result.items[0].notice, '任务已暂停，断点已保存。'); assert.match(result.items[1].error, /NotFound/);
  for (const mutate of [value => value.items.pop(), value => { value.items[1].id = value.items[0].id; }, value => { value.items[1].id = 'extra-task'; }]) {
    const broken = structuredClone(fixture.controlResult); mutate(broken);
    const bridge = createDesktopBridge({ invoke: async () => broken });
    const runner = createControlRunner(request => bridge.controlTasks(request));
    const result = await runner.run('Pause', targets);
    assert.match(result.error, /未能确认/); assert.deepEqual(result.items, []);
  }
});
