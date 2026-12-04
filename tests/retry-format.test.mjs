import test from 'node:test';
import assert from 'node:assert/strict';
import { failureAttempts, retryNotice } from '../frontend/format.js';

// 新错误显示发生时的预算；旧错误仅保留次数，不能猜测上限或套用当前配置。
test('失败次数区分新预算与历史缺失字段', () => {
  assert.equal(failureAttempts({ errorChunk: 6, errorAttempts: 12, errorAttemptLimit: 12 }), '第 6 块，已尝试 12 次，总上限 12 次');
  assert.equal(failureAttempts({ errorChunk: 6, errorAttempts: 3 }), '第 6 块，已尝试 3 次，上限未记录');
  assert.equal(failureAttempts({ errorChunk: 0, errorAttempts: 0 }), '不适用或未记录');
});

// 退避结束后撤销提示；等待中的次数取自真实快照，避免仍显示三次预算。
test('自动重试文案使用快照预算并清除终态', () => {
  const message = retryNotice({ retry: { waiting: 2, attempt: 4, limit: 12, at: '2026-12-01T00:00:00Z' } });
  assert.match(message, /2 个分块等待重试/);
  assert.match(message, /第 4 次，总上限 12 次/);
  assert.doesNotMatch(message, /\/3/);
  assert.equal(retryNotice({ retry: { waiting: 0 } }), '');
  assert.doesNotMatch(retryNotice({ retry: { waiting: 1, attempt: 2 } }), /总上限/);
});
