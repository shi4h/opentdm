import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createDesktopBridge, serviceCommands } from '../frontend/bridge/desktop.js';
import * as contracts from '../frontend/bridge/contracts.js';
import { createSubmissionGate } from '../frontend/submission-gate.js';
import { createSubscription, createWindowLifecycle } from '../frontend/bridge/lifecycle.js';
import { createListRefresh } from '../frontend/list-refresh.js';
import { transferMetrics, taskState } from '../frontend/format.js';
import { applicable } from '../frontend/control-model.js';

/** 合成完整投影仅用于契约测试，不进入产品运行入口或真实任务库。 */
function task() {
  return { id: 'task-a', filename: 'test.bin', directory: 'C:\\test', state: 'finalizing', operation: '', notice: '', error: '', errorStage: '',
    removing: false, ranges: true, restart: false, size: '10', downloaded: '10', speed: 4, remaining: 2,
    connections: 8, runningConnections: 8, activeTransfers: 0, waitingResources: 0,
    errorAt: null, errorChunk: 0, errorAttempts: 0, errorAttemptLimit: 0, retry: { waiting: 0, attempt: 0, limit: 0, at: null },
    chunks: [{ start: '0', end: '9', downloaded: '10', complete: true, state: 'complete' }] };
}

test('18 个服务参数、回执及宿主登记一致', async () => {
  const action = { error: '服务尚未接入', notice: '' };
  const cases = {
    addDownload: [{ submission: 's', url: 'https://example.test/file', directory: 'C:\\test', filename: '' }, { id: '', field: 'form', error: '未接入' }],
    addDownloads: [{ batchID: 'b', directory: 'C:\\test', items: [{ key: 'k', url: 'https://example.test/file' }] }, { items: [], accepted: 0, rejected: 0, field: 'form', error: '未接入' }],
    controlTasks: [{ action: 'Pause', ids: ['task-a'] }, { items: [], error: '未接入' }],
    readHfCredentialStatus: [undefined, { configured: false, error: '未接入' }], saveHfToken: [{ token: 'synthetic-token' }, action], clearHfToken: [undefined, action],
    setTaskConnections: [{ id: 'task-a', connections: 32 }, action], readTaskList: [undefined, { revision: '1', view: { tasks: [task()], defaultDirectory: '', storageError: '', closing: false } }],
    setListVisibility: [{ hidden: true }, null], pauseTask: [{ id: 'task-a' }, action], resumeTask: [{ id: 'task-a' }, action], retryTask: [{ id: 'task-a' }, action],
    copyTaskDiagnostic: [{ id: 'task-a' }, action], revealCompletedFile: [{ id: 'task-a' }, action], chooseDownloadDirectory: [{ current: 'C:\\test' }, ''],
    openTaskDetails: [{ id: '' }, null], selectTaskDetails: [{ id: '' }, null], readCurrentDetails: [undefined, { id: 'task-a', revision: '2', task: task() }],
  };
  const build = await readFile(new URL('../src-tauri/build.rs', import.meta.url), 'utf8');
  const host = await readFile(new URL('../src-tauri/src/main.rs', import.meta.url), 'utf8');
  assert.equal(Object.keys(serviceCommands).length, 18);
  for (const [method, [request, response]] of Object.entries(cases)) {
    const calls = [];
    const bridge = createDesktopBridge({ invoke: async (...args) => { calls.push(args); return structuredClone(response); } });
    const result = await bridge[method](request);
    assert.deepEqual(calls, [[serviceCommands[method], request === undefined ? {} : { request }]]);
    assert.ok(build.includes(`"${serviceCommands[method]}"`) && host.includes(`commands::${serviceCommands[method]}`));
    if (method === 'readTaskList') assert.equal(result.view.tasks[0].size, 10);
    if (method === 'readCurrentDetails') assert.equal(result.task.chunks[0].end, 9);
    if (method === 'chooseDownloadDirectory') assert.equal(result, '');
  }
});

test('已知拒绝释放提交身份，通信未知保留原请求并脱敏', async () => {
  let fail = false; const calls = [];
  const bridge = createDesktopBridge({ invoke: async (_, { request }) => {
    calls.push(request);
    if (fail) throw 'secret=sensitive-token';
    return { id: '', field: 'form', error: '未接入' };
  } });
  const gate = createSubmissionGate({ invoke: (_, request) => bridge.addDownload(request) });
  const operation = { method: 'Add', request: { submission: 'stable', url: 'https://example.test' } };
  assert.equal((await gate.send(operation)).response.error, '未接入');
  assert.equal(gate.state().uncertain, false);
  fail = true;
  assert.equal((await gate.send(operation)).unknown, true);
  await gate.send({ method: 'Add', request: { submission: 'different' } });
  assert.equal(calls.at(-1).submission, 'stable');
  await assert.rejects(bridge.saveHfToken({ token: 'synthetic' }), error => !error.message.includes('sensitive-token') && error.code === 'RESULT_UNKNOWN');
});

test('批次回执拒绝缺项、重复 ID、错误 key 和不一致统计', async () => {
  const request = { items: [{ key: 'a' }, { key: 'b' }] };
  const valid = { error: '', field: '', accepted: 2, rejected: 0, items: ['a', 'b'].map((key, index) => ({ key, index, id: `id-${key}`, filename: key, field: '', error: '' })) };
  assert.equal(contracts.batchAddResult(valid, request).accepted, 2);
  for (const mutate of [x => x.items.pop(), x => { x.items[1].id = x.items[0].id; }, x => { x.items[1].key = 'extra'; }, x => { x.accepted = 1; }]) {
    const invalid = structuredClone(valid); mutate(invalid);
    assert.throws(() => contracts.batchAddResult(invalid, request), contracts.BridgeError);
  }
  assert.throws(() => contracts.controlResult({ error: '', items: [{ id: 'extra', error: '', notice: '' }] }, { ids: ['a'] }), contracts.BridgeError);
});

test('在途参数不会被页面修改，整数边界及串任务详情被拒绝', async () => {
  let finish;
  const bridge = createDesktopBridge({ invoke: () => new Promise(resolve => { finish = resolve; }) });
  const request = { action: 'Pause', ids: ['a'] };
  const pending = bridge.controlTasks(request); request.ids[0] = 'b';
  finish({ error: '', items: [{ id: 'a', error: '', notice: '' }] });
  assert.equal((await pending).items[0].id, 'a');
  assert.equal(contracts.safeInteger('9007199254740991'), Number.MAX_SAFE_INTEGER);
  for (const value of ['9007199254740992', 9007199254740992, NaN, Infinity, 1.5]) assert.throws(() => contracts.safeInteger(value));
  assert.throws(() => contracts.currentDetails({ id: 'other', revision: 1, task: task() }));
  assert.throws(() => contracts.listSnapshot({ revision: 1, view: { tasks: [{ ...task(), size: '9007199254740992' }], defaultDirectory: '', storageError: '', closing: false } }));
});

test('5 个事件解包 payload，选择与列表分别归一化版本', async () => {
  const events = new Map(); let released = 0;
  const bridge = createDesktopBridge({ listen: async (name, handler) => { events.set(name, handler); return () => released++; } });
  const results = []; const errors = [];
  const specs = [
    ['onListSnapshot', 'downloads:snapshot', { revision: '2', view: { tasks: [], defaultDirectory: '', storageError: '', closing: false } }],
    ['onListInvalidated', 'downloads:changed', null], ['onShutdownStarted', 'downloads:shutdown', null],
    ['onDetailSelection', 'details:selected', { id: 'a', revision: '3' }], ['onDetailsClosing', 'details:closing', null],
  ];
  const subscriptions = specs.map(([method]) => bridge[method](value => results.push(value), error => errors.push(error)));
  await Promise.all(subscriptions.map(item => item.ready));
  for (const [, name, payload] of specs) events.get(name)({ payload, id: 99 });
  assert.equal(results[0].revision, 2); assert.equal(results[3].revision, 3); assert.equal(results.length, 5);
  events.get('details:selected')({ payload: { id: 'a', revision: '9007199254740992' } });
  assert.equal(errors.length, 1);
  for (const sub of subscriptions) { sub.dispose(); sub.dispose(); }
  assert.equal(released, 5);
});

test('关闭先于注册成功时立即注销，迟到回调不渲染也不读取', async () => {
  let complete; let callback; let released = 0; let rendered = 0; let read = 0;
  const subscription = createSubscription(handler => { callback = handler; return new Promise(resolve => { complete = resolve; }); }, () => rendered++);
  const lifecycle = createWindowLifecycle({ subscriptions: [subscription], readInitial: () => read++, onError: assert.fail });
  await Promise.resolve();
  lifecycle.dispose(); lifecycle.dispose();
  callback('late'); complete(() => released++);
  await lifecycle.ready;
  assert.equal(released, 1); assert.equal(rendered, 0); assert.equal(read, 0);
});

test('先订阅再读取可接收注册期间终态，任一注册失败释放其他监听', async () => {
  let finish; const order = []; let released = 0;
  const first = createSubscription(callback => { callback('terminal'); return () => released++; }, value => order.push(value));
  const second = createSubscription(() => new Promise(resolve => { finish = resolve; }), () => {});
  const lifecycle = createWindowLifecycle({ subscriptions: [first, second], readInitial: () => order.push('read'), onError: assert.fail });
  await Promise.resolve(); assert.deepEqual(order, ['terminal']);
  finish(() => released++); await lifecycle.ready;
  assert.deepEqual(order, ['terminal', 'read']); lifecycle.dispose(); assert.equal(released, 2);
  let failures = 0;
  const good = createSubscription(() => () => released++, () => {});
  const bad = createSubscription(() => Promise.reject(new Error('注册失败')), () => {});
  await createWindowLifecycle({ subscriptions: [good, bad], readInitial: assert.fail, onError: () => failures++ }).ready;
  assert.equal(failures, 1); assert.equal(released, 3);
});

test('未接入列表不永久重试，完成处理保留分类且禁止暂停', async () => {
  let scheduled = 0; let errors = 0;
  const list = createListRefresh({ read: async () => { throw new contracts.BridgeError('未接入', 'NOT_READY'); }, render: assert.fail,
    onError: () => errors++, schedule: () => scheduled++, cancel: () => {} });
  await list.refresh(); list.dispose();
  assert.equal(errors, 1); assert.equal(scheduled, 0);
  assert.equal(taskState(task()), '完成处理中');
  assert.equal(applicable(task(), 'Pause'), false);
  assert.deepEqual(transferMetrics(task()), { percent: 100, speed: 0, remaining: -1 });
  assert.equal(transferMetrics({ size: 0, downloaded: 0, state: 'queued' }).percent, 0);
});
