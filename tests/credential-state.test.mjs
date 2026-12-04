import test from 'node:test';
import assert from 'node:assert/strict';
import { createCredentialState } from '../frontend/credential-state.js';

// deferred 将绑定回执时序交给测试，覆盖关闭、重开和迟到响应，避免依赖真实网络延时。
function deferred() { let resolve; const promise = new Promise(r => { resolve = r; }); return { promise, resolve }; }
const tick = () => new Promise(resolve => setImmediate(resolve));

test('保存与清除互斥，渲染状态不携带 Token', async () => {
  let configured = false;
  const states = [];
  const pending = deferred();
  let writes = 0;
  const model = createCredentialState({ read: async () => ({ configured }), save: async token => { writes++; assert.equal(token, 'hf_fixture'); await pending.promise; configured = true; return { notice: '已保存' }; }, clear: async () => { writes++; configured = false; return {}; }, render: value => states.push(value) });
  model.open(); await tick();
  const writing = model.save('hf_fixture');
  await model.clear();
  assert.equal(writes, 1);
  pending.resolve(); await writing;
  assert.equal(states.at(-1).configured, true);
  assert.equal(states.at(-1).busy, false);
  assert.ok(!JSON.stringify(states).includes('hf_fixture'));
  await model.clear();
  assert.equal(states.at(-1).configured, false);
});

test('关闭重开时旧写入回执不覆盖新窗口，完成后读取真实状态', async () => {
  const pending = deferred();
  const states = [];
  let configured = false;
  const model = createCredentialState({ read: async () => ({ configured }), save: async () => { await pending.promise; configured = true; return { notice: '旧窗口回执' }; }, clear: async () => ({}), render: value => states.push(value) });
  model.open(); await tick();
  const writing = model.save('hf_fixture');
  model.close(); model.open();
  assert.equal(states.at(-1).busy, true);
  pending.resolve(); await writing;
  assert.equal(states.at(-1).configured, true);
  assert.equal(states.at(-1).notice, '');
});

test('旧状态读取和关闭后的异常不重新绘制凭据窗口', async () => {
  const first = deferred();
  const states = [];
  let reads = 0;
  const model = createCredentialState({ read: () => ++reads === 1 ? first.promise : Promise.resolve({ configured: true }), save: async () => ({}), clear: async () => ({}), render: value => states.push(value) });
  model.open(); model.close(); model.open(); await tick();
  first.resolve({ configured: false }); await tick();
  assert.equal(states.at(-1).configured, true);
  model.close(); const count = states.length;
  await model.save('hf_fixture');
  assert.equal(states.length, count);
});

test('输入错误不启用清除，损坏的存储状态允许清除恢复', async () => {
  let storedError = '';
  let clears = 0;
  const states = [];
  const model = createCredentialState({ read: async () => ({ configured: false, error: storedError }), save: async () => ({ error: '输入格式错误' }), clear: async () => { clears++; return {}; }, render: value => states.push(value) });
  model.open(); await tick();
  await model.save('invalid');
  assert.equal(states.at(-1).canClear, false);
  await model.clear(); assert.equal(clears, 0);
  model.close(); storedError = '密文损坏'; model.open(); await tick();
  assert.equal(states.at(-1).canClear, true);
  await model.clear(); assert.equal(clears, 1);
});
