import { desktop } from './bridge/desktop.js';
import { createWindowLifecycle } from './bridge/lifecycle.js';
import { bytes, remaining, taskState, errorTime, retryNotice, failureAttempts, transferMetrics } from './format.js';
import { createDetailRefresh } from './detail-refresh.js';
import { clearChunks, renderChunks } from './detail-chunks.js';
import { connectionSummary } from './connections.js';
import { setProperty } from './dom-text.js';
import { initTheme } from './theme.js';
import { stateTone } from './unified-model.js';

initTheme();

let currentTask;
let pending;
let disposed = false;
let available = false;
let closing = false;
const refresh = createDetailRefresh({
  read: desktop.readCurrentDetails,
  render: renderTask,
  shouldPoll: () => false,
  onError: () => showActionResult('读取详情失败，正在重试…', true),
  delay: () => document.hidden ? 2000 : 500,
});

function setText(id, value) {
  const element = document.getElementById(id);
  if (element.textContent !== value) element.textContent = value;
}

function showActionResult(message, error = false) {
  setText('detail-error', message);
  document.querySelector('#detail-error').classList.toggle('success', !error);
}

function renderTask(task) {
  if (currentTask?.id !== task?.id) {
    showActionResult('');
    document.querySelector('.detail-content').scrollTop = 0;
  }
  currentTask = task;
  if (!task) { renderEmpty(); return; }
  const values = {
    'task-name': task.filename,
    'task-directory': task.directory,
    'task-size': bytes(task.size),
    'task-state': taskState(task),
    'task-ranges': task.restart ? '不支持安全续传，未完整时从头下载' : task.rangeKnown ? '支持 Range 断点续传' : '尚未确认',
  };
  for (const [id, value] of Object.entries(values)) setText(id, value);
  document.getElementById('task-state').dataset.tone = stateTone({ kind: 'standard', task });

  setText('task-note', retryNotice(task) || (task.state === 'finalizing' ? '正在校验并发布完整文件…' : taskState(task)));
  const metrics = transferMetrics(task);
  setProperty(document.querySelector('#task-progress'), 'value', metrics.percent);
  setText('task-downloaded', `已下载 ${bytes(task.downloaded)}`);
  setText('task-speed', `速度 ${bytes(metrics.speed)}/s`);
  setText('task-remaining', `剩余时间 ${remaining(metrics.remaining)}`);
  setText('task-connections', connectionSummary(task));

  setProperty(document.querySelector('#failure-panel'), 'hidden', !task.error);
  setText('error-stage', task.errorStage || '未记录（早期任务）');
  setText('error-time', errorTime(task.errorEpoch ? new Date(task.errorEpoch * 1000).toISOString() : task.errorAt));
  setText('error-attempts', failureAttempts(task));
  setText('error-reason', task.error || '—');

  const acting = pending?.id === task.id && pending?.revision === refresh.revision();
  setProperty(document.querySelector('#copy-diagnostic'), 'disabled', acting || !task.error);
  setProperty(document.querySelector('#retry-task'), 'disabled', acting || Boolean(task.operation) || (task.state !== 'failed' && !(task.state === 'finalizing' && task.error)));
  setText('retry-task', task.operation === 'checking' ? '校验中…' : '重试');
  renderChunks(task);
}

function renderEmpty() {
  setText('task-connections', '选择任务后显示并发设置');
  for (const id of ['task-name', 'task-directory', 'task-size', 'task-ranges']) setText(id, '—');
  setText('task-state', available ? '等待任务信息' : '服务尚未接入');
  document.getElementById('task-state').dataset.tone = 'paused';
  setText('task-note', available ? '选择下载任务后显示实际进度' : '任务服务尚未接入，当前没有可显示的任务详情。');
  setProperty(document.querySelector('#task-progress'), 'value', 0);
  setText('task-downloaded', '已下载 —');
  setText('task-speed', '速度 —');
  setText('task-remaining', '剩余时间 —');
  setProperty(document.querySelector('#failure-panel'), 'hidden', true);
  setProperty(document.querySelector('#copy-diagnostic'), 'disabled', true);
  setProperty(document.querySelector('#retry-task'), 'disabled', true);
  setText('retry-task', '重试');
  clearChunks();
}

async function performAction(action) {
  if (!currentTask || disposed || pending?.revision === refresh.revision()) return;
  const id = currentTask.id;
  const token = { id, revision: refresh.revision() };
  pending = token;
  renderTask(currentTask);
  showActionResult(action === 'Retry' ? '正在校验并重试原任务…' : '正在复制诊断…');
  try {
    const operation = action === 'Retry' ? desktop.retryTask : desktop.copyTaskDiagnostic;
    const result = await operation({ id });
    if (!disposed && refresh.revision() === token.revision) showActionResult(result.error || result.notice || '已接收重试，沿用原任务。', Boolean(result.error));
  } catch {
    if (!disposed && refresh.revision() === token.revision) showActionResult('未能确认操作结果，请重试。', true);
  } finally {
    if (pending === token) pending = undefined;
    refresh.refresh();
  }
}

function disposeDetails() {
  if (disposed) return;
  disposed = true;
  refresh.dispose();
  lifecycle.dispose();
}

const lifecycle = createWindowLifecycle({
  subscriptions: [
    desktop.onDetailSelection(message => refresh.select(message), () => showActionResult('详情选择格式无效，请重新打开。', true)),
    desktop.onListInvalidated(() => refresh.refresh()),
    desktop.onDetailsClosing(disposeDetails),
  ],
  readInitial: async () => {
    const status = await desktop.readBootstrapStatus();
    if (disposed) return;
    available = status.downloadsReady;
    await refresh.refresh();
  },
  onError: () => showActionResult('详情监听建立失败，请关闭后重新打开。', true),
});

window.addEventListener('pagehide', disposeDetails, { once: true });
renderEmpty();

async function closeDetails() {
  if (closing || disposed) return;
  closing = true;
  try { await desktop.closeDetails(); }
  catch { closing = false; showActionResult('关闭失败，请使用标题栏关闭按钮重试。', true); }
}

document.querySelector('#close-details').addEventListener('click', closeDetails);
document.querySelector('#copy-diagnostic').addEventListener('click', () => performAction('CopyDiagnostic'));
document.querySelector('#retry-task').addEventListener('click', () => performAction('Retry'));
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') closeDetails();
});
