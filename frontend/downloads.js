import { desktop } from './bridge/desktop.js';
import { createWindowLifecycle } from './bridge/lifecycle.js';
import { bytes, remaining, taskState, retryNotice, transferMetrics } from './format.js';
import { matchesFilter, visibleSelection, listSummary } from './list-model.js';
import { createListRefresh } from './list-refresh.js';
import { setText, setProperty, setAttribute } from './dom-text.js';
import { controlPresentation } from './control-presentation.js';
import { installHFCredentials } from './hf-credentials.js';
import { installConnectionsDialog } from './connections.js';
import { installAddForm } from './add-form.js';
import { createControlSelection } from './control-model.js';
import { installBatchControls } from './batch-controls.js';
import { installBtPanel } from './bt.js';

const feedback = document.querySelector('#feedback');
const rows = new Map();
let selectedID = '';
let filter = '全部任务';
let snapshot = { tasks: [], closing: false };
let available = false;
let disposed = false;
let serviceMessage = '下载与任务服务尚未接入。';
let refreshFailed = false;
let shutdownPhase;
let detailCommands = Promise.resolve();
let openingDetails = false;
let locatingID = '';
const tableArea = document.querySelector('.table-area');
const scrollPositions = new Map();
const pendingActions = new Map();
const checked = createControlSelection();
const batchControls = installBatchControls({ call: desktop.controlTasks, refresh, changed: () => renderRows() });
const listRefresh = createListRefresh({
  read: desktop.readTaskList,
  render: view => {
    snapshot = view;
    if (shutdownPhase) snapshot.closing = true;
    if (refreshFailed) { showFeedback('', false); refreshFailed = false; }
    render();
  },
  onError: error => {
    // 未接入不是保存失败，也不需要永久重连；真正通信错误保留短暂重连提示。
    if (error?.code === 'NOT_READY') { available = false; serviceMessage = error.message; render(); return; }
    refreshFailed = true; showFeedback('暂时无法读取任务状态，正在重新连接…');
  },
});

// controlTask 锁定本次操作的任务身份，等待后端确认；切换选择不会把迟到结果应用到另一任务。
async function controlTask(action) {
  // 勾选优先于焦点：固定当前可见集合，混合状态完整提交供后端逐项反馈。
  const targets = checked.visible(snapshot.tasks, filter);
  if (batchControls.busy || snapshot.closing || snapshot.storageError) return;
  if (targets.length) { if (!pendingActions.size) await batchControls.run(action, targets); return; }
  const task = visibleSelection(snapshot.tasks, filter, selectedID);
  if (!task || pendingActions.has(task.id) || task.operation || snapshot.closing) return;
  // 无安全续传能力时在点击前已有按钮提示，操作回执再次说明会完整重下，避免误以为保留偏移。
  pendingActions.set(task.id, action);
  renderRows();
  showFeedback(action === 'Pause' ? '正在停止传输并保存断点…' : task.restart && task.downloaded < task.size ? '正在校验下载源；本任务将从头下载。' : '正在校验断点…', false);
  refresh();
  try {
    const operation = { Pause: desktop.pauseTask, Resume: desktop.resumeTask, Retry: desktop.retryTask }[action];
    const result = await operation({ id: task.id });
    // 修复等待期间切换焦点后旧单项回执覆盖新任务提示的问题，成功与异常都核对原身份。
    if (visibleSelection(snapshot.tasks, filter, selectedID)?.id === task.id) showFeedback(result.error || result.notice || (action === 'Retry' ? '已接收重试，沿用原任务。' : action === 'Pause' ? '任务已暂停。' : '任务已继续。'), Boolean(result.error));
  } catch { if (visibleSelection(snapshot.tasks, filter, selectedID)?.id === task.id) showFeedback('未能确认操作结果，请查看任务状态后重试。'); }
  finally { pendingActions.delete(task.id); refresh(); }
}

// renderControls 按引擎事实启用操作，暂停中、完成处理中与退出期间不能提交冲突动作。
function renderControls() {
  const task = visibleSelection(snapshot.tasks, filter, selectedID);
  const pending = task && pendingActions.get(task.id);
  const blocked = !task || pending || task.operation || batchControls.busy || snapshot.closing || snapshot.storageError;
  const targets = checked.visible(snapshot.tasks, filter);
  const actions = controlPresentation({ task, targets, pending, busy: batchControls.busy, hasPending: pendingActions.size > 0, closing: snapshot.closing, storageError: snapshot.storageError });
  // 一次写入最终展示值；同一快照不会在单项和批量文案之间来回切换。
  for (const [action, state] of Object.entries(actions)) {
    const button = document.getElementById(action.toLowerCase());
    setText(button, state.text); setProperty(button, 'disabled', state.disabled);
    if (state.title !== undefined) setProperty(button, 'title', state.title);
  }
  // 详情与文件定位仍使用可见焦点，不随批量目标切换；重复快照跳过相同的反射属性写入。
  setProperty(document.querySelector('#details'), 'disabled', !task || openingDetails || snapshot.closing);
  setProperty(document.querySelector('#configure-connections'), 'disabled', Boolean(blocked || ['completed', 'finalizing'].includes(task.state)));
  const locate = document.querySelector('#locate');
  setProperty(locate, 'disabled', Boolean(blocked || locatingID || task.state !== 'completed'));
  setText(locate, locatingID ? '正在定位…' : '打开所在目录');
  const notice = task?.removing ? task.notice || '删除未完成，可重试删除；最终文件会保留。' : task ? retryNotice(task) || (task.state === 'failed' ? `${task.errorStage || '失败'}：${task.error}。可查看详情或重试原任务。` : task.notice) || (task.state === 'paused' && task.restart ? '此任务不支持安全断点续传，点击继续将从头下载。' : '') : '';
  const hiddenSelection = selectedID && !task && snapshot.tasks.some(item => item.id === selectedID);
  renderBatchSelection(targets);
  setText(document.querySelector('#task-notice'), hiddenSelection ? '所选任务不在当前分类中。请选择可见任务，或切回原分类继续操作。' : notice === feedback.textContent ? '' : notice);
}

// renderBatchSelection 统一批量按钮、全选半选与数量提示；单任务详情仍使用独立焦点。
function renderBatchSelection(targets) {
  // 目标集合来自同一次控件计算，隐藏项只保留身份，不加入操作数量。
  const visibleCount = snapshot.tasks.filter(task => matchesFilter(task, filter)).length;
  const all = document.querySelector('#select-visible');
  setProperty(all, 'checked', visibleCount > 0 && targets.length === visibleCount);
  setProperty(all, 'indeterminate', targets.length > 0 && targets.length < visibleCount);
  setProperty(all, 'disabled', !visibleCount || snapshot.closing);
  setText(document.querySelector('#selection-summary'), checked.size ? `当前勾选 ${targets.length} 项，隐藏 ${checked.size - targets.length} 项不参与；${targets.length ? '批量操作使用勾选，详情和定位使用焦点。' : '未勾选可见项，操作当前焦点任务。'}` : '未勾选；操作当前焦点任务。空格切换勾选，Ctrl+A 全选可见任务。');
}

// locateCompleted 固定点击时的任务身份，迟到回执不覆盖另一任务或分类的提示。
async function locateCompleted() {
  const task = visibleSelection(snapshot.tasks, filter, selectedID);
  if (!task || task.state !== 'completed' || locatingID || snapshot.closing) return;
  locatingID = task.id;
  renderControls();
  try {
    const result = await desktop.revealCompletedFile({ id: task.id });
    if (visibleSelection(snapshot.tasks, filter, selectedID)?.id === task.id) showFeedback(result.error || result.notice, Boolean(result.error));
  } catch {
    if (visibleSelection(snapshot.tasks, filter, selectedID)?.id === task.id) showFeedback('未能定位完成文件，请重试。');
  } finally { locatingID = ''; renderControls(); }
}

// showFeedback 区分正常回执与故障，避免创建成功也显示为红色错误。
function showFeedback(message, error = true) {
  setText(feedback, message);
  feedback.classList.toggle('success', !error);
}

// openDetails 通过任务身份打开唯一原生详情窗口，不用当前行序号关联任务。
async function openDetails() {
  const task = visibleSelection(snapshot.tasks, filter, selectedID);
  if (!task || openingDetails || snapshot.closing) return;
  openingDetails = true;
  renderControls();
  // 选择与打开共用顺序队列；快速双击或键盘切换不能让早发的绑定调用最后覆盖新选择。
  detailCommands = detailCommands.catch(() => {}).then(() => {
    if (visibleSelection(snapshot.tasks, filter, selectedID)?.id === task.id) return desktop.openTaskDetails({ id: task.id });
  });
  try { await detailCommands; }
  catch { showFeedback('无法打开详情，请重试。'); }
  finally { openingDetails = false; renderControls(); }
}

// selectTask 只改变焦点任务并让唯一详情跟随；批量勾选集合不随方向键或点击转移。
function selectTask(id) {
  selectedID = id;
  renderRows();
  // 排队期间已被后续选择替代的操作不必发送，剩余调用按用户操作顺序串行完成。
  detailCommands = detailCommands.catch(() => {}).then(() => {
    if (selectedID === id) return desktop.selectTaskDetails({ id });
  }).catch(() => { if (selectedID === id) showFeedback('详情切换失败，请重新打开详情。'); });
}

// navigateRows 只在当前可见行间移动；主动键盘导航允许滚动，后台进度刷新不抢焦点。
function navigateRows(event, id) {
  const visible = snapshot.tasks.filter(task => matchesFilter(task, filter));
  const index = visible.findIndex(task => task.id === id);
  const positions = { ArrowDown: Math.min(index + 1, visible.length - 1), ArrowUp: Math.max(index - 1, 0), Home: 0, End: visible.length - 1 };
  if (!(event.key in positions) || !visible.length) return;
  event.preventDefault();
  const next = visible[positions[event.key]].id;
  selectTask(next);
  rows.get(next).focus({ preventScroll: true });
  rows.get(next).scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

// createRow 只创建一次节点，进度刷新保留选中状态、滚动位置和键盘焦点。
function createRow(task) {
  const row = document.createElement('tr');
  row.tabIndex = 0;
  row.dataset.id = task.id;
  for (let index = 0; index < 7; index++) row.append(document.createElement('td'));
  const checkbox = document.createElement('input');
  checkbox.type = 'checkbox'; checkbox.tabIndex = -1; checkbox.setAttribute('aria-label', `选择 ${task.filename}`);
  row.cells[0].className = 'selection-cell'; row.cells[0].append(checkbox);
  checkbox.addEventListener('click', event => { event.stopPropagation(); checked.toggle(task.id); selectTask(task.id); row.focus({ preventScroll: true }); });
  // 点击选择与双击详情分离；键盘 Enter 同样可以打开所选任务。
  row.addEventListener('click', () => selectTask(task.id));
  row.addEventListener('dblclick', event => { if (event.target.tagName !== 'INPUT') openDetails(); });
  row.addEventListener('keydown', event => {
    if (event.target.tagName === 'INPUT') return;
    // 空格只切换当前行勾选，方向键只移动焦点；Ctrl+A 不选入被分类隐藏的任务。
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'a') { event.preventDefault(); checked.selectVisible(snapshot.tasks, filter, true); renderRows(); }
    else if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); if (event.key === ' ') checked.toggle(task.id); selectTask(task.id); if (event.key === 'Enter') openDetails(); }
    else navigateRows(event, task.id);
  });
  document.querySelector('#tasks').append(row);
  rows.set(task.id, row);
  return row;
}

// renderRows 更新有限频率快照的文字，不替换整张表；100% 进度不覆盖“完成处理中”事实。
function renderRows() {
  const position = { top: tableArea.scrollTop, left: tableArea.scrollLeft };
  // 消失任务的 DOM 与勾选一起清理，不能让旧行在未来删除功能接入后继续接受操作。
  checked.reconcile(snapshot.tasks);
  const existing = new Set(snapshot.tasks.map(task => task.id));
  for (const [id, row] of rows) if (!existing.has(id)) { if (row.contains(document.activeElement)) document.querySelector('[data-filter][aria-current]').focus(); row.remove(); rows.delete(id); }
  if (selectedID && !existing.has(selectedID)) selectedID = '';
  let visible = 0;
  const selected = visibleSelection(snapshot.tasks, filter, selectedID);
  const tabStop = selected?.id ?? snapshot.tasks.find(task => matchesFilter(task, filter))?.id;
  for (const task of snapshot.tasks) {
    const row = rows.get(task.id) ?? createRow(task);
    setProperty(row, 'hidden', !matchesFilter(task, filter));
    if (!row.hidden) visible++;
    setProperty(row, 'tabIndex', !row.hidden && task.id === tabStop ? 0 : -1);
    row.classList.toggle('selected', task.id === selectedID);
    row.classList.toggle('batch-selected', checked.has(task.id));
    setProperty(row.cells[0].firstElementChild, 'checked', checked.has(task.id));
    setAttribute(row, 'aria-selected', String(checked.has(task.id)));
    setAttribute(row, 'aria-label', `${task.filename}，${taskState(task)}`);
    // 文件名和错误来自网络，按纯文本渲染，完整路径放入提示便于确认保存位置。
    const metrics = transferMetrics(task);
    const values = [task.filename, taskState(task), bytes(task.size), `${metrics.percent.toFixed(1)}%`, `${bytes(metrics.speed)}/s`, remaining(metrics.remaining)];
    values.forEach((value, index) => setText(row.children[index + 1], value));
    setProperty(row.children[1], 'title', `${task.directory}\\${task.filename}`);
    setProperty(row.children[2], 'title', task.error || task.notice || taskState(task));
  }
  setText(document.querySelector('#visible-count'), `${visible} 个任务`);
  const empty = document.querySelector('.empty-state');
  setProperty(empty, 'hidden', visible > 0);
  setText(empty.querySelector('h2'), !available ? '下载功能尚未接入' : snapshot.tasks.length ? '此分类暂无任务' : '还没有下载任务');
  setText(empty.querySelector('p'), !available ? serviceMessage : snapshot.tasks.length ? '可以切换分类查看其他任务，或添加新的下载链接。' : '添加 HTTP、HTTPS、FTP 或 HLS（m3u8）链接，开始下载文件。');
  // 状态变化可能隐藏焦点所在行；将焦点退回当前分类，不让焦点落到不可见元素。
  const focusedRow = document.activeElement?.closest('tr');
  if (focusedRow?.hidden) document.querySelector('[data-filter][aria-current]').focus({ preventScroll: true });
  tableArea.scrollTop = position.top;
  tableArea.scrollLeft = position.left;
  renderControls();
}

// render 计算列表计数与总速度；退出保存反馈独立于已持久化的任务状态。
function render() {
  renderRows();
  const summary = listSummary(snapshot.tasks);
  for (const button of document.querySelectorAll('[data-filter]')) setText(button.lastElementChild, summary.counts[button.dataset.filter]);
  setText(document.querySelector('#total-count'), `任务 ${summary.counts['全部任务']}`);
  setText(document.querySelector('#active-count'), `下载中 ${summary.counts['下载中']}`);
  setText(document.querySelector('#total-speed'), `总速度 ${bytes(summary.speed)}/s`);
  setText(document.querySelector('#status'), shutdownPhase === 'saveFailed' ? '保存未完成' : snapshot.closing ? available ? '正在停止并保存…' : '正在关闭…' : !available ? '服务尚未接入' : snapshot.storageError ? '保存失败，等待重试' : '就绪');
  for (const id of ['add', 'empty-add', 'hf-credentials']) setProperty(document.querySelector(`#${id}`), 'disabled', !available || snapshot.closing || Boolean(snapshot.storageError));
  btPanel.sync();
  if (snapshot.storageError) showFeedback(`任务保存失败：${snapshot.storageError}。请检查磁盘后重试关闭保存。`);
}

// refresh 只发起合并后的单次读取；推送和回执共用版本校验，不能把旧进度覆盖回来。
function refresh() { return listRefresh.refresh(); }

// updateVisibility 只在可见性变化时通知后端；失败仍能继续接收正常频率的真实快照。
function updateVisibility() {
  desktop.setListVisibility({ hidden: document.hidden }).catch(() => {});
}

document.querySelector('#select-visible').addEventListener('change', event => { checked.selectVisible(snapshot.tasks, filter, event.target.checked); renderRows(); });
document.querySelector('#details').addEventListener('click', openDetails);
document.querySelector('#locate').addEventListener('click', locateCompleted);
// 删除确认捕获可见勾选，单项回退焦点；确认期间不重新读取选择以扩展目标。
document.querySelector('#remove').addEventListener('click', () => {
  if (batchControls.busy || snapshot.closing || snapshot.storageError || pendingActions.size) return;
  const targets = checked.visible(snapshot.tasks, filter);
  const focused = visibleSelection(snapshot.tasks, filter, selectedID);
  batchControls.confirmRemoval(targets.length ? targets : focused ? [focused] : []);
});
document.querySelector('#pause').addEventListener('click', () => controlTask('Pause'));
document.querySelector('#resume').addEventListener('click', () => controlTask('Resume'));
document.querySelector('#retry').addEventListener('click', () => controlTask('Retry'));
document.querySelectorAll('[data-filter]').forEach(button => button.addEventListener('click', () => {
  scrollPositions.set(filter, { top: tableArea.scrollTop, left: tableArea.scrollLeft });
  filter = button.dataset.filter;
  document.querySelectorAll('[data-filter]').forEach(item => { item.classList.toggle('selected', item === button); item.removeAttribute('aria-current'); });
  button.setAttribute('aria-current', 'page');
  setText(document.querySelector('#filter-title'), filter);
  renderRows();
  // 分类独立记忆滚动；回到长列表时恢复原阅读位置，首次查看分类从顶部开始。
  const position = scrollPositions.get(filter);
  tableArea.scrollTop = position?.top ?? 0;
  tableArea.scrollLeft = position?.left ?? 0;
}));
// 页面销毁先释放监听和刷新链；异步注册晚于关闭也不会留下订阅。
function disposeMain() {
  if (disposed) return;
  disposed = true;
  lifecycle.dispose();
  listRefresh.dispose();
  btPanel.dispose();
  document.removeEventListener('visibilitychange', updateVisibility);
}
const btPanel = installBtPanel({
  btChooseTorrent: desktop.btChooseTorrent,
  btPreview: desktop.btPreview,
  btAdd: desktop.btAdd,
  btList: desktop.btList,
  btControl: desktop.btControl,
  btReceipt: desktop.btReceipt,
  btTrackers: desktop.btTrackers,
  onBtChanged: desktop.onBtChanged,
  chooseDirectory: desktop.chooseDownloadDirectory,
  defaultDirectory: () => snapshot.defaultDirectory,
  isClosing: () => snapshot.closing || !available,
});
const lifecycle = createWindowLifecycle({
  subscriptions: [
    desktop.onShutdownStarted(reason => {
      // 保存失败仍保留本窗口及任务列表，重试使用同一原生保存入口。
      shutdownPhase = reason || 'saving';
      snapshot.closing = true;
      setProperty(document.querySelector('#retry-close'), 'hidden', reason !== 'saveFailed');
      render();
      if (reason === 'saveFailed') showFeedback('保存未完成。请检查磁盘后重试保存退出。');
    }),
    desktop.onListInvalidated(() => refresh()),
    desktop.onListSnapshot(message => listRefresh.accept(message), () => showFeedback('任务快照格式无效，请重新打开窗口。')),
  ],
  // 注册完成后再读取，终态即使发生在启动期间也不会落入订阅空隙。
  readInitial: async () => {
    const status = await desktop.readBootstrapStatus();
    if (disposed) return;
    available = status.downloadsReady;
    serviceMessage = status.message;
    render();
    updateVisibility();
    await refresh();
    btPanel.refresh();
  },
  onError: () => showFeedback('桌面监听建立失败，请关闭后重新打开应用。'),
});
document.querySelector('#retry-close').addEventListener('click', () => desktop.requestAppClose().catch(() => showFeedback('无法重试保存，请再次关闭窗口。')));
document.addEventListener('visibilitychange', updateVisibility);
window.addEventListener('pagehide', disposeMain, { once: true });
installAddForm({ addDownload: desktop.addDownload, addDownloads: desktop.addDownloads, chooseDirectory: desktop.chooseDownloadDirectory, defaultDirectory: () => snapshot.defaultDirectory, isClosing: () => snapshot.closing || !available, accepted: selectTask, feedback: showFeedback, refresh });
installHFCredentials({ read: desktop.readHfCredentialStatus, save: token => desktop.saveHfToken({ token }), clear: desktop.clearHfToken, isClosing: () => snapshot.closing || !available });
installConnectionsDialog({ call: desktop.setTaskConnections, selected: () => visibleSelection(snapshot.tasks, filter, selectedID), isClosing: () => snapshot.closing || !available, changed: result => {
  // 关闭表单后可能已经切换任务，旧回执只能刷新事实，不能冒充新选择的操作结果。
  if (visibleSelection(snapshot.tasks, filter, selectedID)?.id === result.targetID) showFeedback(result.error || result.notice || '设置已更新。', Boolean(result.error));
  refresh();
} });
render();
