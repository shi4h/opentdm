import test from 'node:test';
import assert from 'node:assert/strict';
import { installDrive } from '../frontend/cloud-files.js';

test('网盘回执丢失时核对原请求，收到部分回执后只提交失败项', async t => {
  const elements = new Map();
  function element() {
    return {
      value: '', open: false,
      showModal() { this.open = true; },
      close() { this.open = false; this.onclose?.(); },
      add(option) { this.value ||= option.value; },
      append() {}, replaceChildren() {}, addEventListener() {},
    };
  }
  globalThis.document = {
    createElement: element,
    getElementById(id) {
      if (!elements.has(id)) elements.set(id, element());
      return elements.get(id);
    },
  };
  globalThis.Option = class { constructor(_text, value) { this.value = value; } };
  t.after(() => { delete globalThis.document; delete globalThis.Option; });
  const get = id => document.getElementById(`drive-${id}`);
  const requests = [];
  const files = ['a', 'b'].map(id => ({ id, path: [id], folder: false, bytes: 5 }));
  const open = installDrive({
    async cloudPanel() { return { accounts: [{ id: 'account', provider: 'uc', name: 'test' }] }; },
    async cloudFiles(request) {
      if (request.action === 'browse') return { group: 'group', items: files };
      requests.push(structuredClone(request));
      if (requests.length === 1) throw new Error('IPC');
      return { items: request.ids.map(item => ({
        item, task: item, error: requests.length === 2 && item === 'b' ? '重试' : '',
      })) };
    },
  });
  let finished;
  open({ provider: 'uc', text: 'share', directory: '/tmp/test', done: id => { finished = id; } });
  await new Promise(resolve => setImmediate(resolve));
  get('all').onclick();
  await get('submit').onclick();
  assert.equal(get('account').disabled, true);
  assert.equal(get('load').disabled, true);
  assert.equal(get('manage').disabled, false);
  assert.equal(get('browser').inert, true);
  assert.equal(get('submit').disabled, false);
  assert.deepEqual(requests[0].ids, ['a', 'b']);
  await get('submit').onclick();
  assert.deepEqual(requests[1], requests[0]);
  assert.equal(get('submit').textContent, '重试未接收项');
  await get('submit').onclick();
  assert.deepEqual(requests[2], { ...requests[0], ids: ['b'] });
  assert.equal(finished, 'b');
});

test('未确认提交遇到凭据过期错误时仍可打开管理账号且保留原请求', async t => {
  const elements = new Map();
  function element() {
    const listeners = new Map();
    return {
      value: '', open: false,
      showModal() { this.open = true; },
      close() {
        this.open = false;
        this.onclose?.();
        for (const fn of [...(listeners.get('close') || [])]) fn();
      },
      add(option) { this.value ||= option.value; },
      append() {}, replaceChildren() {},
      addEventListener(type, fn, opts) {
        if (!listeners.has(type)) listeners.set(type, new Set());
        const wrapped = opts?.once ? () => { listeners.get(type).delete(wrapped); fn(); } : fn;
        listeners.get(type).add(wrapped);
      },
      removeEventListener(type, fn) { listeners.get(type)?.delete(fn); },
    };
  }
  globalThis.document = {
    createElement: element,
    getElementById(id) {
      if (!elements.has(id)) elements.set(id, element());
      return elements.get(id);
    },
  };
  globalThis.Option = class { constructor(_text, value) { this.value = value; } };
  t.after(() => { delete globalThis.document; delete globalThis.Option; });
  const get = id => document.getElementById(`drive-${id}`);
  const cloudDialog = document.getElementById('cloud-dialog');
  const requests = [];
  const files = [{ id: 'a', path: ['a'], folder: false, bytes: 5 }];
  let panelReads = 0;
  const open = installDrive({
    async cloudPanel() {
      panelReads++;
      return { accounts: [{ id: 'account', provider: 'uc', name: 'test' }], loginUnavailable: [] };
    },
    async cloudFiles(request) {
      if (request.action === 'browse') return { group: 'group', items: files };
      requests.push(structuredClone(request));
      if (requests.length === 1) throw new Error('IPC');
      if (requests.length === 2) return { error: '登录窗口已关闭或授权已过期，请重新登录。' };
      return { items: [{ item: 'a', task: 'a', error: '' }] };
    },
  }, () => cloudDialog.showModal());
  let finished;
  open({ provider: 'uc', text: 'share', directory: '/tmp/test', done: id => { finished = id; } });
  await new Promise(resolve => setImmediate(resolve));
  get('all').onclick();
  await get('submit').onclick();
  await get('submit').onclick();
  assert.equal(get('status').textContent, '登录窗口已关闭或授权已过期，请重新登录。');
  assert.equal(get('manage').disabled, false);
  get('manage').onclick();
  cloudDialog.close();
  assert.equal(panelReads, 1);
  assert.equal(get('submit').textContent, '核对原提交');
  await get('submit').onclick();
  assert.deepEqual(requests[2], requests[0]);
  assert.equal(finished, 'a');
});
