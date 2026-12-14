import test from 'node:test';
import assert from 'node:assert/strict';
import { parseConnections, connectionSummary } from '../frontend/connections.js';

test('并发输入限定完整整数，拒绝空值、分数、指数和越界', () => {
  assert.equal(parseConnections('48', 48), 48);
  assert.equal(parseConnections('49', 48), null);
  for (const value of ['1', '8', '16', '32']) assert.equal(parseConnections(value), Number(value));
  for (const value of ['', ' ', '0', '-1', '33', '2.5', '1e1', 'Infinity', '8x']) assert.equal(parseConnections(value), null);
});

test('保存新上限不冒充当前工作，单请求降级也不误报待生效', () => {
  assert.match(connectionSummary({ connections: 16, runningConnections: 8, activeTransfers: 3, waitingResources: 5 }), /本轮设置 8 路，新设置下次开始／继续生效/);
  assert.match(connectionSummary({ connections: 16, runningConnections: 8, activeTransfers: 3, waitingResources: 5 }), /工作分块 3，等待资源 5/);
  const single = connectionSummary({ connections: 8, runningConnections: 8, activeTransfers: 1, restart: true });
  assert.match(single, /按单路下载/);
  assert.doesNotMatch(single, /新设置/);
  assert.match(connectionSummary({}), /配置上限 8 路/);
});
