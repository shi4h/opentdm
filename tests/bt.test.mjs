import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createDesktopBridge, btCommands } from '../frontend/bridge/desktop.js';
import * as contracts from '../frontend/bridge/contracts.js';
import { publicTrackerMagnet } from '../frontend/bt-model.js';

// 只为无 Tracker 的磁力提供候选，避免向公共服务泄露私有站点参数。
test('公共发现保留原始参数并排除已有 Tracker 和超长输入', () => {
  const link = 'magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=%E5%B0%8F.mp4';
  const enhanced = publicTrackerMagnet(link);
  assert.ok(enhanced.startsWith(link + '&tr='));
  const urls = new URL(enhanced).searchParams.getAll('tr');
  assert.ok(urls.some(url => url.startsWith('https://')));
  assert.ok(urls.some(url => url.startsWith('udp://')));
  // 已有 Tracker 可能含私密凭据，编码后的参数名也要识别。
  assert.equal(publicTrackerMagnet(enhanced), '');
  assert.equal(publicTrackerMagnet(link + '&%74r=https%3A%2F%2Fexample.org'), '');
  assert.equal(publicTrackerMagnet(link + 'a'.repeat(8100)), '');
  assert.equal(publicTrackerMagnet('https://example.org'), '');
});
import {
  btStateLabel,
  btPercent,
  hasActiveBtTasks,
  summarizePreviewSelection,
  btDeleteMessage,
  createBtPoller,
} from '../frontend/bt-model.js';

function samplePreview() {
  return {
    name: 'album',
    infoHash: '0123456789abcdef0123456789abcdef01234567',
    total: 65536,
    files: [
      { index: 0, path: 'a.bin', size: 32768 },
      { index: 1, path: 'sub/b.bin', size: 32768 },
    ],
  };
}

function sampleRow(overrides = {}) {
  return {
    id: 'bt-1',
    state: 'downloading',
    generation: 1,
    name: 'album',
    infoHash: '0123456789abcdef0123456789abcdef01234567',
    total: 65536,
    saved: 16384,
    seed: false,
    error: '',
    files: 2,
    selectedFiles: 1,
    ...overrides,
  };
}

test('BT 命令与宿主登记、权限配置和契约一致', async () => {
  const cases = {
    btChooseTorrent: [undefined, { cancelled: false, error: '', preview: samplePreview() }],
    btPreview: [{ magnet: 'magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567', useFile: false }, { error: '', preview: samplePreview() }],
    btAdd: [{ key: 'k-1', magnet: '', useFile: true, directory: 'C:\\downloads', selected: [0] }, { id: 'bt-1', error: '', started: true }],
    btTrackers: [{ id: 'bt-1', generation: 1 }, { labels: ['https://tracker.invalid'], error: '' }],
    btReceipt: [{ id: 'bt-1', generation: 1, start: 0 }, { files: [{ index: 0, path: 'sub/empty', size: 0, selected: true }] }],
    btList: [undefined, { rows: [sampleRow()] }],
    btControl: [{ id: 'bt-1', action: 'delete' }, { error: '', kept: 2 }],
  };
  const build = await readFile(new URL('../src-tauri/build.rs', import.meta.url), 'utf8');
  const host = await readFile(new URL('../src-tauri/src/main.rs', import.meta.url), 'utf8');
  const cap = await readFile(new URL('../src-tauri/capabilities/main.json', import.meta.url), 'utf8');

  assert.equal(Object.keys(btCommands).length, Object.keys(cases).length);
  for (const [method, [request, response]] of Object.entries(cases)) {
    const calls = [];
    const bridge = createDesktopBridge({ invoke: async (...args) => { calls.push(args); return structuredClone(response); } });
    const result = await bridge[method](request);
    const command = btCommands[method];
    assert.deepEqual(calls, [[command, request === undefined ? {} : { request }]]);
    assert.ok(build.includes(`"${command}"`));
    assert.ok(host.includes(`bt::${command}`));
    assert.ok(cap.includes(`"allow-${command.replaceAll('_', '-')}"`));
    if (method === 'btList') assert.equal(result.rows[0].saved, 16384);
    if (method === 'btControl') assert.equal(result.kept, 2);
  }
});

test('BT 契约拒绝未知状态、重复 ID、缺预览和越界整数', () => {
  assert.throws(() => contracts.btListResult({ rows: [sampleRow({ state: 'seeding' })] }), contracts.BridgeError);
  assert.throws(() => contracts.btListResult({ rows: [sampleRow(), sampleRow()] }), contracts.BridgeError);
  assert.throws(() => contracts.btPreviewResult({ error: '' }), contracts.BridgeError);
  assert.throws(() => contracts.btChooseTorrentResult({ cancelled: false, error: '' }), contracts.BridgeError);
  assert.throws(() => contracts.btAddResult({ id: 'bt-1', error: '失败' }), contracts.BridgeError);
  assert.throws(() => contracts.btAddResult({ id: '', error: '' }), contracts.BridgeError);
  assert.throws(() => contracts.btAddResult({ id: 'bt-1', error: '', started: false, notice: 123 }), contracts.BridgeError);
  assert.deepEqual(contracts.btAddResult({ id: 'bt-1', error: '', started: false, notice: 'BT 连接名额已满。' }), {
    id: 'bt-1',
    error: '',
    started: false,
    notice: 'BT 连接名额已满。',
  });
  assert.equal(contracts.btAddResult({ id: 'bt-1', error: '', started: true }).notice, '');
  assert.throws(() => contracts.btListResult({ rows: [sampleRow({ total: '9007199254740992' })] }), contracts.BridgeError);

  assert.equal(contracts.btChooseTorrentResult({ cancelled: true, error: '' }).preview, null);
  assert.equal(contracts.btControlResult({ error: '不支持的操作。' }).kept, 0);
});

test('种子和磁力预览只接受布尔型 Tracker 截断标记，兼容旧预览', () => {
  const result = { cancelled: false, error: '', preview: samplePreview() };
  assert.equal(contracts.btPreviewResult(result).preview.trackersTruncated, false);
  result.preview.trackersTruncated = true;
  assert.equal(contracts.btChooseTorrentResult(result).preview.trackersTruncated, true);
  result.preview.trackersTruncated = 'false';
  assert.throws(() => contracts.btPreviewResult(result), contracts.BridgeError);
});

test('BT 事件 bt:changed 订阅与注销正常工作', async () => {
  const events = new Map();
  let released = 0;
  const bridge = createDesktopBridge({
    listen: async (name, handler) => {
      events.set(name, handler);
      return () => released++;
    },
  });
  let count = 0;
  const sub = bridge.onBtChanged(() => count++, assert.fail);
  await sub.ready;
  events.get('bt:changed')({ payload: null });
  assert.equal(count, 1);
  sub.dispose();
  sub.dispose();
  assert.equal(released, 1);
});

test('BT 预览勾选统计、进度与删除反馈文案正确', () => {
  const preview = samplePreview();
  assert.deepEqual(summarizePreviewSelection(preview, new Set([1])), {
    count: 1,
    total: 32768,
    allSelected: false,
    selectedIndexes: [1],
  });
  assert.deepEqual(summarizePreviewSelection(preview, new Set([1, 0])), {
    count: 2,
    total: 65536,
    allSelected: true,
    selectedIndexes: [0, 1],
  });
  assert.equal(btStateLabel({ state: 'paused' }), '已暂停');
  assert.equal(btPercent(sampleRow({ saved: 16384, total: 65536 })), 25);
  assert.equal(btPercent(sampleRow({ saved: 0, total: 0, state: 'completed' })), 100);
  assert.equal(btDeleteMessage(0), 'BT 任务已删除。');
  assert.equal(btDeleteMessage(3), 'BT 任务已删除；保留了 3 项文件或目录。');
});

test('BT 轮询仅在活动任务期间计时，空闲和隐藏停止，重入合并一次', async () => {
  let rows = [sampleRow({ state: 'downloading' })];
  let hidden = false;
  let reads = 0;
  let scheduled = [];
  let cancelled = 0;
  const rendered = [];

  const poller = createBtPoller({
    read: async () => {
      reads++;
      return { rows };
    },
    render: next => rendered.push(next),
    isHidden: () => hidden,
    intervalMs: 1000,
    schedule: (fn, delay) => {
      const id = scheduled.length + 1;
      scheduled.push({ id, fn, delay });
      return id;
    },
    cancel: () => { cancelled++; },
  });

  await poller.refresh();
  assert.equal(reads, 1);
  assert.equal(rendered.length, 1);
  assert.equal(scheduled.length, 1);
  assert.equal(hasActiveBtTasks(rows), true);
  assert.equal(hasActiveBtTasks([sampleRow({ state: 'removing' })]), false);

  hidden = true;
  poller.onVisibilityChange();
  assert.equal(cancelled, 1);

  hidden = false;
  rows = [sampleRow({ state: 'completed', saved: 65536 })];
  poller.onVisibilityChange();
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(reads, 2);
  assert.equal(scheduled.length, 1); // 全部完成后不再续约定时器
  poller.dispose();
});

test('逐文件回执拒绝乱序和缺失的选择状态', () => {
  const file = { index: 0, path: 'sub/a', selected: false, size: 0 };
  assert.throws(() => contracts.btReceiptResult({ files: [file, file] }), contracts.BridgeError);
  assert.throws(() => contracts.btReceiptResult({ files: [{ ...file, selected: null }] }), contracts.BridgeError);
});
