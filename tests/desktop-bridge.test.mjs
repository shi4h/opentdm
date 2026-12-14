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

const scheduleDefaults = { automatic: true, mechanical: false, tasks: 3, httpTasks: 3, ftpTasks: 3, hlsTasks: 3,
      cloudTasks: 3, btTasks: 3, service: 56, account: 48, host: 32, perTask: 48, downloadKib: 0, uploadKib: 1024, writeKib: 0 };

test('调度和单任务并发分别校验，网盘允许 48 路', () => {
  assert.deepEqual(contracts.scheduling(scheduleDefaults), scheduleDefaults);
  for (const fields of [{ tasks: 0 }, { tasks: 7 }, { host: 49 }, { downloadKib: 1 }]) {
    assert.throws(() => contracts.scheduling({ ...scheduleDefaults, ...fields }), contracts.BridgeError);
  }
  const project = fields => contracts.listSnapshot({ revision: 1, view: {
    tasks: [{ ...task(), ...fields }], defaultDirectory: '', storageError: '', closing: false,
  } }).view.tasks[0];
  assert.equal(project({}).priority, 1);
  assert.equal(project({ provider: 'uc', connections: 48, activeTransfers: 48 }).activeTransfers, 48);
  for (const fields of [{ connections: 33 }, { priority: 3 }, { provider: 'uc', connections: 49 }]) {
    assert.throws(() => project(fields), contracts.BridgeError);
  }
});

test('服务参数、回执及宿主登记一致', async () => {
  const action = { error: '服务尚未接入', notice: '' };
  const cases = {
    addDownload: [{ submission: 's', url: 'https://example.test/file', directory: 'C:\\test', filename: '' }, { id: '', field: 'form', error: '未接入' }],
    addDownloads: [{ batchID: 'b', directory: 'C:\\test', items: [{ key: 'k', url: 'https://example.test/file' }] }, { items: [], accepted: 0, rejected: 0, field: 'form', error: '未接入' }],
    controlTasks: [{ action: 'Pause', ids: ['task-a'] }, { items: [], error: '未接入' }],
    readHfCredentialStatus: [undefined, { configured: false, error: '未接入' }], saveHfToken: [{ token: 'synthetic-token' }, action], clearHfToken: [undefined, action],
    playback: [{ action: 'status' }, { error: '', player: '', active: null }],
    scheduling: [{ config: null }, scheduleDefaults],
    setTaskConnections: [{ id: 'task-a', connections: 32 }, action], readTaskList: [undefined, { revision: '1', view: { tasks: [task()], defaultDirectory: '', storageError: '', closing: false } }],
    renewTaskSource: [{ id: 'task-a', generation: 2, url: 'https://example.test/file', restart: false }, { ...action, canRestart: false }],
    cloudPanel: [{ page: 0 }, { accounts: [], copies: [], providers: [], loginUnavailable: [], more: false }],
    cloudFiles: [{ action: 'login', challenge: null }, { error: '无法登录' }],
    cloudAction: [{ action: 'policy', id: 'a'.repeat(64), policy: 'direct' }, action],
    setListVisibility: [{ hidden: true }, null], pauseTask: [{ id: 'task-a' }, action], resumeTask: [{ id: 'task-a' }, action], retryTask: [{ id: 'task-a' }, action],
    copyTaskDiagnostic: [{ id: 'task-a' }, action], revealCompletedFile: [{ id: 'task-a' }, action], chooseDownloadDirectory: [{ current: 'C:\\test' }, ''],
    openTaskDetails: [{ id: '' }, null], selectTaskDetails: [{ id: '' }, null], readCurrentDetails: [undefined, { id: 'task-a', revision: '2', task: task() }],
  };
  const build = await readFile(new URL('../src-tauri/build.rs', import.meta.url), 'utf8');
  const host = await readFile(new URL('../src-tauri/src/main.rs', import.meta.url), 'utf8');
  assert.deepEqual(Object.keys(serviceCommands).sort(), Object.keys(cases).sort());
  for (const [method, [request, response]] of Object.entries(cases)) {
    const calls = [];
    const bridge = createDesktopBridge({ invoke: async (...args) => { calls.push(args); return structuredClone(response); } });
    const result = await bridge[method](request);
    assert.deepEqual(calls, [[serviceCommands[method], request === undefined ? {} : { request }]]);
    assert.ok(build.includes(`"${serviceCommands[method]}"`) && host.includes(`${method === 'playback' ? 'playback' : 'commands'}::${serviceCommands[method]}`));
    if (method === 'readTaskList') assert.equal(result.view.tasks[0].size, 10);
    if (method === 'readCurrentDetails') assert.equal(result.task.chunks[0].end, 9);
    if (method === 'chooseDownloadDirectory') assert.equal(result, '');
  }
});

test('换链校验只接受有效代次和明确的重下回执', () => {
  const result = { error: '版本不一致', notice: '', canRestart: true };
  assert.equal(contracts.renewResult(result, { restart: false }).canRestart, true);
  assert.throws(() => contracts.renewResult(result, { restart: true }), contracts.BridgeError);
  assert.throws(() => contracts.renewResult({ ...result, error: '' }, { restart: false }), contracts.BridgeError);
  const snapshot = fields => contracts.listSnapshot({ revision: 1, view: {
    tasks: [{ ...task(), state: 'paused', canRenew: true, ...fields }], defaultDirectory: '', storageError: '', closing: false,
  } });
  assert.equal(snapshot({ generation: '2' }).view.tasks[0].generation, 2);
  for (const invalid of [{}, { generation: -1 }, { generation: 2, removing: true }, { generation: 2, state: 'completed' }]) {
    assert.throws(() => snapshot(invalid), contracts.BridgeError);
  }
});

test('网盘面板只投影账号与副本管理字段，拒绝未知清理状态和无效归属', () => {
  const account = { id: 'a'.repeat(64), provider: 'quark', name: '账号', isDefault: true, expired: false, policy: 'session', pending: null, cipher: 'fixture-private' };
  const copy = { id: 'b'.repeat(32), account: account.id, provider: account.provider, directory: 'OpenTDM', state: 'review', bytes: '100', released: true, retained: false, token: 'fixture-private' };
  const fixture = { accounts: [account], copies: [copy], providers: ['quark', 'aliyun'], loginUnavailable: ['aliyun'], more: false };
  const restored = contracts.cloudPanel(fixture);
  assert.deepEqual(restored.loginUnavailable, ['aliyun']);
  assert.equal(restored.copies[0].bytes, 100);
  assert.ok(!JSON.stringify(restored).includes('fixture-private'));
  for (const loginUnavailable of [['other'], ['xunlei'], 'aliyun']) {
    assert.throws(() => contracts.cloudPanel({ ...fixture, loginUnavailable }), contracts.BridgeError);
  }
  for (const fields of [{ state: 'unknown' }, { account: '' }, { released: 'false' }, { bytes: -1 }]) {
    assert.throws(() => contracts.cloudPanel({ ...fixture, copies: [{ ...copy, ...fields }] }), contracts.BridgeError);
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

test('夸克选择只展示目录投影，逐文件回执须对应本次选择', () => {
  const id = '1'.repeat(64);
  const item = { id, path: ['目录', 'file.bin'], folder: false, bytes: 8 };
  const listing = { group: 'a'.repeat(32), items: [{ ...item, locator: 'private', token: 'private' }] };
  assert.deepEqual(contracts.cloudFiles(listing, { action: 'browse' }).items, [item]);
  const request = { action: 'submit', ids: [id] };
  const row = { item: id, task: 't1', duplicate: true, error: '' };
  assert.deepEqual(contracts.cloudFiles({ items: [row] }, request).items, [row]);
  for (const items of [[], [row, row], [{ ...row, item: '2'.repeat(64) }], [{ ...row, task: null }]]) {
    assert.throws(() => contracts.cloudFiles({ items }, request), contracts.BridgeError);
  }
});

test('夸克分享文本优先于多行批量，分组按字节汇总', async () => {
  const { detectInputSource } = await import('../frontend/unified-model.js');
  const { groupSummary } = await import('../frontend/cloud-files.js');
  assert.equal(detectInputSource('分享\nhttps://pan.quark.cn/s/abc\n提取码：1234').kind, 'quark');
  assert.equal(detectInputSource('https://pan.quark.cn.invalid/s/abc').kind, 'single');
  const tasks = [{ state: 'completed', size: 10, downloaded: 10, speed: 0 }, { state: 'downloading', size: 90, downloaded: 10, speed: 4 }];
  assert.match(groupSummary(tasks), /1\/2 项 .*20\.0% .*4 B\/s .*20 秒/);
});

test('三家分享识别、同名账号过滤和目录检索', async () => {
  const { detectInputSource } = await import('../frontend/unified-model.js');
  const { availableAccounts, searchableFiles } = await import('../frontend/cloud-files.js');
  const services = ['uc', 'aliyun', 'xunlei'];
  const accounts = services.map((provider, i) => ({
    id: String(i).repeat(64), provider, name: '同名', isDefault: true, expired: false, policy: 'ask', pending: null,
  }));
  const panel = contracts.cloudPanel({ providers: services, loginUnavailable: [], accounts, copies: [], more: false });
  for (const [host, provider] of [['drive.uc.cn', 'uc'], ['www.alipan.com', 'aliyun'], ['aliyundrive.com', 'aliyun'], ['pan.xunlei.com', 'xunlei']]) {
    assert.equal(detectInputSource(`分享\nhttps://${host}/s/example\n提取码：abc1`).kind, provider);
    assert.equal(detectInputSource(`https://${host}.invalid/s/example`).kind, 'single');
    const expected = accounts.find(account => account.provider === provider);
    assert.deepEqual(availableAccounts([...panel.accounts, { ...expected, expired: true }], provider), [expected]);
    const file = { path: [provider, 'Clip.MP4'], folder: false };
    const rows = [file, { path: [provider, 'clip.zip'], folder: false }, { path: [provider], folder: true }];
    assert.deepEqual(searchableFiles(rows, ` ${provider}/clip `, 'video'), [file]);
    assert.deepEqual(contracts.cloudFiles({ state: 'done', credential: 'private' }, { action: 'login', provider }), { state: 'done' });
  }
});


test('播放命令只投影已选文件和播放器状态，拒绝无效文件序号', () => {
  const files = [{ index: 0, name: 'album/tone.wav' }];
  assert.deepEqual(contracts.playback({ error: '', files, address: 'private' }), { error: '', files });
  assert.throws(() => contracts.playback({ error: '', files: [{ index: -1, name: 'clip.mp4' }] }), contracts.BridgeError);
  assert.deepEqual(contracts.playback({ error: '', active: 'a', player: 'mpv', token: 'private' }),
    { error: '', active: 'a', player: 'mpv' });
});

test('扫码桥接按网盘投影二维码并拒绝外部图片地址', () => {
  const id = 'a'.repeat(32);
  const jpeg = '/9j//9k=';
  const bits = '0'.repeat(441);
  const aliyun = { action: 'login', provider: 'aliyun' };
  const scan = { state: 'scan', id };
  assert.deepEqual(contracts.cloudFiles({ ...scan, jpeg, token: 'fixture-private' }, aliyun), { ...scan, jpeg });
  assert.deepEqual(contracts.cloudFiles({ ...scan, bits }, { action: 'login', provider: 'quark' }), { ...scan, bits });
  for (const invalid of [undefined, 'https://example.invalid/qr.jpg', '/9j?abcd', '/9j/' + 'A'.repeat(180000)]) {
    assert.throws(() => contracts.cloudFiles({ ...scan, jpeg: invalid }, aliyun), contracts.BridgeError);
  }
});
