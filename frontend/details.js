import { desktop } from './bridge/desktop.js';
import { createWindowLifecycle } from './bridge/lifecycle.js';
import { bytes, remaining, taskState, errorTime, retryNotice, failureAttempts, transferMetrics } from './format.js';
import { createDetailRefresh } from './detail-refresh.js';
import { clearChunks, renderChunks } from './detail-chunks.js';
import { connectionSummary } from './connections.js';
import { setProperty } from './dom-text.js';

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

// setText 只更新发生变化的文本，避免半秒快照重复重绘错误时间及长段原因。
function setText(id, value) {
  const element = document.getElementById(id);
  if (element.textContent !== value) element.textContent = value;
}

// showActionResult 区分正常操作回执与错误；复制成功和重试接收沿用主题的次要文字色。
function showActionResult(message, error = false) {
  setText('detail-error', message);
  document.querySelector('#detail-error').classList.toggle('success', !error);
}

// renderTask 显示任务事实与最近一次失败，继续尝试时保留旧诊断，成功后随后端清除。
function renderTask(task) {
  if (currentTask?.id !== task?.id) {
    showActionResult('');
    // 切换时旧表格滚动位置可能遮住新文件名；回到元数据区域，让用户先确认操作对象。
    document.querySelector('.detail-content').scrollTop = 0;
  }
  currentTask = task;
  if (!task) { renderEmpty(); return; }
  const values = { 'task-name': task.filename, 'task-directory': task.directory, 'task-size': bytes(task.size), 'task-state': taskState(task), 'task-ranges': task.restart ? '不支持安全续传，未完整时从头下载' : task.rangeKnown ? '支持 Range 断点续传' : '尚未确认' };
  for (const [id, value] of Object.entries(values)) setText(id, value);
  // 自动重试摘要来自真实工作线程；总进度满时仍必须等待校验与发布成功。
  setText('task-note', retryNotice(task) || (task.state === 'finalizing' ? '正在校验并发布完整文件…' : taskState(task)));
  // 相同 value/disabled/hidden 仍会产生属性变更；只写变化值以减少长时刷新分配。
  const metrics = transferMetrics(task);
  setProperty(document.querySelector('#task-progress'), 'value', metrics.percent);
  setText('task-downloaded', `已下载 ${bytes(task.downloaded)}`);
  setText('task-speed', `速度 ${bytes(metrics.speed)}/s`);
  setText('task-remaining', `剩余时间 ${remaining(metrics.remaining)}`);
  setText('task-connections', connectionSummary(task));
  // 错误字段来自脱敏快照，不拼接 HTML；早期记录未保存阶段时明确标为未记录。
  setProperty(document.querySelector('#failure-panel'), 'hidden', !task.error);
  setText('error-stage', task.errorStage || '未记录（早期任务）');
  setText('error-time', errorTime(task.errorEpoch ? new Date(task.errorEpoch * 1000).toISOString() : task.errorAt));
  // 历史错误保留原次数，新错误使用发生时的预算，避免恢复后显示当前策略冒充历史。
  setText('error-attempts', failureAttempts(task));
  setText('error-reason', task.error || '—');
  const acting = pending?.id === task.id && pending?.revision === refresh.revision();
  setProperty(document.querySelector('#copy-diagnostic'), 'disabled', acting || !task.error);
  setProperty(document.querySelector('#retry-task'), 'disabled', acting || Boolean(task.operation) || (task.state !== 'failed' && !(task.state === 'finalizing' && task.error)));
  setText('retry-task', task.operation === 'checking' ? '校验中…' : '重试');
  renderChunks(task);
}

// renderEmpty 在切换或任务不存在时撤掉旧内容和操作，防止误把上个任务的状态当作新任务。
function renderEmpty() {
  setText('task-connections', '选择任务后显示并发设置');
  for (const id of ['task-name', 'task-directory', 'task-size', 'task-ranges']) setText(id, '—');
  setText('task-state', available ? '等待任务信息' : '服务尚未接入');
  setText('task-note', available ? '选择下载任务后显示实际进度' : '任务服务尚未接入，当前没有可显示的任务详情。');
  setProperty(document.querySelector('#task-progress'), 'value', 0);
  // 失败面板和按钮必须同时清空；只擦文件名仍可能对旧失败任务执行重试。
  setText('task-downloaded', '已下载 —');
  setText('task-speed', '速度 —');
  setText('task-remaining', '剩余时间 —');
  setProperty(document.querySelector('#failure-panel'), 'hidden', true);
  setProperty(document.querySelector('#copy-diagnostic'), 'disabled', true);
  setProperty(document.querySelector('#retry-task'), 'disabled', true);
  setText('retry-task', '重试');
  clearChunks();
}

// performAction 捕获点击时的任务身份；切换详情后不把旧任务的回执当成新任务结果。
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
  } catch { if (!disposed && refresh.revision() === token.revision) showActionResult('未能确认操作结果，请重试。', true); }
  finally { if (pending === token) pending = undefined; refresh.refresh(); }
}

// disposeDetails 覆盖页面销毁和原生关闭；取消本窗口订阅后，迟到消息不能恢复刷新。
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
  // 先建立选择订阅再读取，窗口初建时错过的早期事件由最新快照补齐。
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

// closeDetails 只请求关闭自身；失败保留读取能力，成功后由原生事件统一清理。
async function closeDetails() {
  if (closing || disposed) return;
  closing = true;
  try { await desktop.closeDetails(); }
  catch { closing = false; showActionResult('关闭失败，请使用标题栏关闭按钮重试。', true); }
}

document.querySelector('#close-details').addEventListener('click', closeDetails);
document.querySelector('#copy-diagnostic').addEventListener('click', () => performAction('CopyDiagnostic'));
document.querySelector('#retry-task').addEventListener('click', () => performAction('Retry'));
// 详情没有编辑表单，Escape 可安全用于关闭，并为键盘操作提供直接出口。
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') closeDetails();
});
