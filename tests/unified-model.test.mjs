import test from 'node:test';
import assert from 'node:assert/strict';
import {
  detectInputSource,
  matchesBtFilter,
  unifiedSummary,
  filterUnifiedItems,
  fileCategory,
  stateTone,
} from '../frontend/unified-model.js';

test('统一输入识别准确区分空输入、单链接、批量链接、磁力链接与混排磁力', () => {
  assert.equal(detectInputSource('  \n  ').kind, 'empty');
  assert.equal(detectInputSource('https://example.com/a.zip').kind, 'single');
  assert.equal(detectInputSource('ftp://files.example.com/b.iso\n').kind, 'single');
  assert.equal(detectInputSource('https://a.com/1\n\nhttps://a.com/2').kind, 'batch');
  assert.equal(detectInputSource('https://a.com/1\nhttps://a.com/2').lines.length, 2);

  const magnet = detectInputSource('  MAGNET:?xt=urn:btih:0123456789abcdef  ');
  assert.equal(magnet.kind, 'magnet');
  assert.equal(magnet.magnet, 'MAGNET:?xt=urn:btih:0123456789abcdef');

  const mixed = detectInputSource('https://a.com/1\nmagnet:?xt=urn:btih:abc');
  assert.equal(mixed.kind, 'mixed-magnet');
  assert.equal(mixed.mixedMagnet, true);
});

test('统一计数与状态筛选同时覆盖常规任务与 BT 任务，速度不伪造 BT 吞吐', () => {
  const std = [
    { id: '1', filename: 'a.mp4', state: 'downloading', speed: 2048, removing: false, operation: '' },
    { id: '2', filename: 'b.zip', state: 'completed', speed: 0, removing: false, operation: '' },
    { id: '3', filename: 'c.iso', state: 'paused', speed: 0, removing: false, operation: '' },
  ];
  const bt = [
    { id: 'bt-1', name: 'ubuntu.iso', infoHash: 'abcd', state: 'downloading', total: 100, saved: 50, seed: false },
    { id: 'bt-2', name: 'album', infoHash: 'ef01', state: 'removing', total: 100, saved: 100, seed: false },
  ];
  const summary = unifiedSummary(std, bt);
  assert.equal(summary.counts['全部任务'], 5);
  assert.equal(summary.counts['下载中'], 2);
  assert.equal(summary.counts['已完成'], 1);
  assert.equal(summary.counts['已暂停'], 1);
  assert.equal(summary.counts['失败'], 1);
  assert.equal(summary.speed, 2048);

  assert.equal(matchesBtFilter(bt[0], '下载中'), true);
  assert.equal(matchesBtFilter(bt[1], '失败'), true);

  const onlyBt = filterUnifiedItems({ standardTasks: std, btRows: bt, filter: '全部任务', protocol: 'bt' });
  assert.equal(onlyBt.length, 2);
  assert.equal(onlyBt[0].uid, 'bt:bt-1');

  const searched = filterUnifiedItems({ standardTasks: std, btRows: bt, filter: '全部任务', query: 'iso' });
  assert.deepEqual(searched.map(item => item.uid), ['std:3', 'bt:bt-1']);
});

test('文件类型图标分类与状态色调映射正确', () => {
  assert.equal(fileCategory('model.safetensors'), 'model');
  assert.equal(fileCategory('clip.m3u8'), 'video');
  assert.equal(fileCategory('archive.tar.gz'), 'archive');
  assert.equal(fileCategory('noext'), 'file');

  assert.equal(stateTone({ kind: 'standard', task: { state: 'downloading', retry: { waiting: 1 } } }), 'warning');
  assert.equal(stateTone({ kind: 'standard', task: { state: 'completed' } }), 'success');
  assert.equal(stateTone({ kind: 'bt', bt: { state: 'downloading' } }), 'active');
  assert.equal(stateTone({ kind: 'bt', bt: { state: 'removing' } }), 'danger');
});
