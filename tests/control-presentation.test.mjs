import test from 'node:test';
import assert from 'node:assert/strict';
import { controlPresentation } from '../frontend/control-presentation.js';

// present 构造非阻塞界面上下文，状态变化由真实业务字段表达，不断言 DOM helper 的内部实现。
function present(task, targets = []) { return controlPresentation({ task, targets, pending: undefined, busy: false, hasPending: false, closing: false, storageError: '' }); }

test('单项暂停、失败、待清理和空态产生正确的最终操作', () => {
  assert.equal(present({ state: 'paused' }).Resume.disabled, false);
  assert.equal(present({ state: 'failed' }).Retry.disabled, false);
  const removing = present({ state: 'paused', removing: true, operation: 'removeFailed' });
  assert.equal(removing.Remove.text, '重试删除'); assert.equal(removing.Remove.disabled, false);
  assert.equal(removing.Resume.disabled, true);
  assert.ok(Object.values(present(undefined)).every(button => button.disabled));
});

test('批量语义一次生成最终数量和适用性，不被焦点任务的状态覆盖', () => {
  const targets = [{ state: 'downloading' }, { state: 'failed' }, { state: 'paused', restart: true, downloaded: 1, size: 10 }];
  const controls = present({ state: 'completed' }, targets);
  assert.equal(controls.Pause.text, '暂停 (3)'); assert.equal(controls.Pause.disabled, false);
  assert.equal(controls.Resume.text, '继续 (3)'); assert.equal(controls.Resume.disabled, false);
  assert.match(controls.Resume.title, /从头下载/);
  assert.equal(controls.Retry.disabled, false); assert.equal(controls.Remove.disabled, false);
});

test('等待批量回执和退出时保留目标文案并禁用动作，单项校验仍显示真实状态', () => {
  const context = { task: { state: 'paused', operation: 'checking' }, targets: [], busy: false, hasPending: false, closing: false, storageError: '' };
  assert.equal(controlPresentation(context).Resume.text, '校验中…');
  for (const extra of [{ busy: true }, { closing: true }, { storageError: '写入失败' }, { hasPending: true }]) {
    const controls = controlPresentation({ ...context, task: undefined, targets: [{ state: 'paused' }], ...extra });
    assert.ok(Object.values(controls).every(button => button.disabled));
    assert.equal(controls.Resume.text, '继续 (1)');
  }
});
