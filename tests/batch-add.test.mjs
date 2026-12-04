import test from 'node:test';
import assert from 'node:assert/strict';
import { createBatchDraft } from '../frontend/batch-model.js';
import { createSubmissionGate } from '../frontend/submission-gate.js';

// ids 固定测试身份，便于证明请求重发复用条目而不是重新产生键。
function ids() { let counter = 0; return () => `fixture-${++counter}`; }

test('空行被忽略，失败重试保留原行号和条目键，成功项不重发', () => {
  const draft = createBatchDraft({ text: '\nhttps://example/a\r\n \ninvalid\nhttps://example/b', directory: 'C:/downloads', connections: 8, makeID: ids() });
  const original = draft.request();
  assert.deepEqual(draft.rows().map(row => row.line), [2, 4, 5]);
  draft.apply({ items: [{ key: original.items[2].key, id: 'task-b', filename: 'b.bin' }, { key: original.items[0].key, id: 'task-a' }, { key: original.items[1].key, error: '链接错误' }] });
  assert.deepEqual(draft.request().items.map(item => item.key), [original.items[1].key]);
  assert.equal(draft.request().batchID, original.batchID);
  draft.defaults({ directory: 'C:/retry', connections: 32 });
  assert.equal(draft.request().directory, 'C:/retry');
  assert.equal(draft.request().connections, 32);
  assert.equal(draft.request().items.length, 1);
  assert.ok(!JSON.stringify(draft.rows()).includes('https://'));
  const correction = draft.correct(original.items[1].key, { url: 'https://example/fixed', directory: 'C:/other', filename: 'fixed.bin', connections: 16 });
  assert.equal(correction.items[0].key, original.items[1].key);
  assert.equal(draft.request().items[0].directory, 'C:/other');
  draft.apply({ items: [{ key: correction.items[0].key, id: 'task-fixed' }] });
  assert.equal(draft.request().items.length, 0);
  assert.throws(() => draft.correct(correction.items[0].key, { url: 'changed' }));
});

test('批量输入边界在准备阶段阻止空批、超过一百行和超长数据', () => {
  const base = { directory: 'C:/downloads', connections: 8, makeID: ids() };
  assert.throws(() => createBatchDraft({ ...base, text: '\n ' }));
  assert.throws(() => createBatchDraft({ ...base, text: Array(101).fill('https://example/file').join('\n') }));
  assert.throws(() => createBatchDraft({ ...base, text: '文'.repeat(100000) }));
});

test('通信未知冻结原请求，重复点击及调用者修改不能创建第二次提交', async () => {
  let resolve;
  const waiting = new Promise(r => { resolve = r; });
  const calls = [];
  let count = 0;
  const gate = createSubmissionGate({ invoke: async (method, request) => { calls.push(structuredClone(request)); if (++count === 1) { await waiting; throw new Error('响应丢失'); } return { id: 'original-task', error: '' }; } });
  const operation = { method: 'Add', kind: 'single', request: { submission: 'original', url: 'original-url' } };
  const first = gate.send(operation);
  operation.request.url = 'changed';
  assert.equal(await gate.send(operation), null);
  resolve();
  assert.equal((await first).unknown, true);
  assert.equal(gate.state().uncertain, true);
  const result = await gate.send({ method: 'Add', request: { submission: 'new' } });
  assert.equal(result.response.id, 'original-task');
  assert.deepEqual(calls[0], calls[1]);
  assert.equal(calls[1].url, 'original-url');
  assert.equal(gate.state().uncertain, false);
});

test('不完整批次回执按未知处理，完整的逐项业务拒绝可以释放输入', async () => {
  let count = 0;
  const operation = { method: 'AddBatch', request: { batchID: 'batch', items: [{ key: 'first' }, { key: 'second' }] } };
  const gate = createSubmissionGate({ invoke: async () => ++count === 1 ? { items: [{ key: 'first', id: 'accepted' }] } : { items: [{ key: 'second', error: '无权限' }, { key: 'first', id: 'accepted' }] } });
  assert.equal((await gate.send(operation)).unknown, true);
  assert.equal((await gate.send()).response.items.length, 2);
  assert.equal(gate.state().uncertain, false);
});
