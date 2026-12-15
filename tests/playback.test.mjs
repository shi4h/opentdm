import test from 'node:test';
import assert from 'node:assert/strict';
import { playback, BridgeError } from '../frontend/bridge/contracts.js';
import { buffering, clock, playbackPosition } from '../frontend/viewer.js';

test('仅内置播放接收指定格式的临时回环地址', () => {
  const request = { action: 'play', internal: true };
  const path = 'a'.repeat(32);
  const result = { error: '', session: 3, position: 3520, address: `http://127.0.0.1:50123/${path}` };
  assert.deepEqual(playback({ ...result, token: 'private' }, request), result);
  for (const address of [`http://localhost:50123/${path}`, `http://127.0.0.1:99999/${path}`, `${result.address}?x`, null]) {
    assert.throws(() => playback({ ...result, address }, request), BridgeError);
  }
  assert.throws(() => playback(result, { action: 'play' }), BridgeError);
  assert.equal(playback({ ...result, address: null }, { action: 'play' }).address, null);
});

test('播放历史仅保留文件定位与续播字段，拒绝越界位置与序号', () => {
  const item = { id: 'movie', index: 0, generation: 5, position: 1234, name: 'a.mp4' };
  const history = entries => playback({ error: '', history: entries }, { action: 'history' }).history;
  assert.deepEqual(history([{ ...item, source: 'private' }]), [item]);
  assert.throws(() => history([{ ...item, index: -1 }]), BridgeError);
  assert.throws(() => history(Array(51).fill(item)), BridgeError);
  assert.throws(() => playback({ error: '', position: -1 }, { action: 'position' }), BridgeError);
  assert.equal(clock(3723456), '1:02:03');
  assert.equal(clock(NaN), '--:--');
  assert.equal(clock(Infinity), '--:--');
  assert.equal(clock(-1), '--:--');
});

test('下载失败、续播跳转和提前结束时保留最后有效位置，正常播完才清零', () => {
  const item = { ready: true, position: 6464 };
  const video = { duration: 24, currentTime: 0 };
  for (const event of [{ error: {} }, { seeking: true }, { ended: true }, { currentTime: NaN }]) {
    assert.equal(playbackPosition({ ...video, ...event }, item), 6464);
  }
  assert.equal(playbackPosition(video, { ...item, ready: false }), 6464);
  assert.equal(playbackPosition(video, { ...item, failed: true }), 6464);
  assert.equal(playbackPosition({ ...video, currentTime: 8.125 }, item), 8125);
  assert.equal(playbackPosition({ ...video, currentTime: 24, ended: true }, item), 0);
});

test('跳到缺口后已收到 seeked 和 playing，播放时钟推进才结束缓冲', () => {
  const item = { ready: true, waiting: false, seekTime: 19.32 };
  const video = { currentTime: 19.32, readyState: 4, HAVE_FUTURE_DATA: 3 };
  assert.equal(buffering(video, item), true);
  assert.equal(buffering({ ...video, paused: true }, item), false);
  assert.equal(buffering({ ...video, currentTime: 19.49 }, item), false);
  assert.equal(buffering({ ...video, currentTime: 19.49, readyState: 2 }, item), true);
});
