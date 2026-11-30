import { Call, Events } from '/wails/runtime.js';
import { bytes, remaining, taskState, retryNotice } from './format.js';
import { matchesFilter, visibleSelection, listSummary } from './list-model.js';
import { createListRefresh } from './list-refresh.js';
import { setText } from './dom-text.js';

const feedback = document.querySelector('#feedback');
let dialog;
let form;
let fields;
const rows = new Map();
let selectedID = '';
let filter = '全部任务';
let snapshot = { tasks: [], closing: false };
let submission = '';
let submitting = false;
let directoryPending = false;
let refreshFailed = false;
let detailCommands = Promise.resolve();
let openingDetails = false;
let locatingID = '';
const tableArea = document.querySelector('.table-area');
const scrollPositions = new Map();
const pendingActions = new Map();
const listRefresh = createListRefresh({
  read: () => Call.ByName('main.DownloadService.ReadList'),
  render: view => {
    snapshot = view;
    if (refreshFailed) { showFeedback('', false); refreshFailed = false; }
    render();
  },
  onError: () => { refreshFailed = true; showFeedback('暂时无法读取任务状态，正在重新连接…'); },
});

// controlTask 锁定本次操作的任务身份，等待后端确认；切换选择不会把迟到结果应用到另一任务。
async function controlTask(action) {
  const task = visibleSelection(snapshot.tasks, filter, selectedID);
  if (!task || pendingActions.has(task.id) || task.operation || snapshot.closing) return;
  // 无安全续传能力时在点击前已有按钮提示，操作回执再次说明会完整重下，避免误以为保留偏移。
  pendingActions.set(task.id, action);
  renderRows();
  showFeedback(action === 'Pause' ? '正在停止传输并保存断点…' : task.restart && task.downloaded < task.size ? '正在校验下载源；本任务将从头下载。' : '正在校验断点…', false);
  refresh();
  try {
    const result = await Call.ByName(`main.DownloadService.${action}`, task.id);
    showFeedback(result.error || result.notice || (action === 'Retry' ? '已接收重试，沿用原任务。' : '任务已继续。'), Boolean(result.error));
  } catch { showFeedback('未能确认操作结果，请查看任务状态后重试。'); }
  finally { pendingActions.delete(task.id); refresh(); }
}

// renderControls 按引擎事实启用操作，暂停中、合并中与退出期间不能提交冲突动作。
function renderControls() {
  const task = visibleSelection(snapshot.tasks, filter, selectedID);
  const pending = task && pendingActions.get(task.id);
  const blocked = !task || pending || task.operation || snapshot.closing || snapshot.storageError;
  const pause = document.querySelector('#pause');
  const resume = document.querySelector('#resume');
  const retry = document.querySelector('#retry');
  pause.disabled = Boolean(blocked || !['queued', 'downloading'].includes(task.state));
  resume.disabled = Boolean(blocked || task.state !== 'paused');
  retry.disabled = Boolean(blocked || task.state !== 'failed');
  // 筛选隐藏所选行时所有操作停用，防止按钮操作一个用户当前看不到的任务。
  document.querySelector('#details').disabled = !task || openingDetails || snapshot.closing;
  const locate = document.querySelector('#locate');
  locate.disabled = Boolean(blocked || locatingID || task.state !== 'completed');
  setText(locate, locatingID ? '正在定位…' : '打开所在目录');
  setText(pause, pending === 'Pause' || task?.operation === 'pausing' ? '暂停中…' : '暂停');
  setText(resume, pending === 'Resume' || task?.operation === 'checking' && task.state === 'paused' ? '校验中…' : '继续');
  setText(retry, pending === 'Retry' || task?.operation === 'checking' && task.state === 'failed' ? '校验中…' : '重试');
  resume.title = task?.restart && task.downloaded < task.size ? '源不支持 Range 或没有版本标识，继续将从头下载' : '核对断点后继续下载';
  const notice = task ? retryNotice(task) || (task.state === 'failed' ? `${task.errorStage || '失败'}：${task.error}。可查看详情或重试原任务。` : task.notice) || (task.state === 'paused' && task.restart ? '此任务不支持安全断点续传，点击继续将从头下载。' : '') : '';
  const hiddenSelection = selectedID && !task && snapshot.tasks.some(item => item.id === selectedID);
  setText(document.querySelector('#task-notice'), hiddenSelection ? '所选任务不在当前分类中。请选择可见任务，或切回原分类继续操作。' : notice === feedback.textContent ? '' : notice);
}

// locateCompleted 固定点击时的任务身份，迟到回执不覆盖另一任务或分类的提示。
async function locateCompleted() {
  const task = visibleSelection(snapshot.tasks, filter, selectedID);
  if (!task || task.state !== 'completed' || locatingID || snapshot.closing) return;
  locatingID = task.id;
  renderControls();
  try {
    const result = await Call.ByName('main.DownloadService.LocateCompleted', task.id);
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

// ensureAddForm 首次新增时才创建编辑控件，空窗口不初始化闲置表单及其原生输入服务。
function ensureAddForm() {
  if (dialog) return;
  document.body.append(document.querySelector('#add-template').content.cloneNode(true));
  dialog = document.querySelector('#add-dialog');
  form = document.querySelector('#add-form');
  fields = { url: form.elements.url, directory: form.elements.directory, filename: form.elements.filename };
  // 同一表单保留错误输入与幂等身份，关闭重开不会重复绑定事件。
  document.querySelector('#cancel-add').addEventListener('click', () => dialog.close());
  document.querySelector('#choose-directory').addEventListener('click', chooseDirectory);
  form.addEventListener('submit', submitDownload);
  form.addEventListener('input', () => { if (!submitting) submission = ''; });
}

// openAdd 保留失败和取消后的输入；同一未结束提交不能通过重新打开表单重复发送。
function openAdd() {
  if (snapshot.closing) return;
  ensureAddForm();
  if (!fields.directory.value) fields.directory.value = snapshot.defaultDirectory ?? '';
  dialog.showModal();
  (submitting ? document.querySelector('#cancel-add') : fields.url).focus();
}

// clearErrors 在用户再次提交前清除上一轮错误，同时恢复输入框的可访问状态。
function clearErrors() {
  setText(document.querySelector('#form-error'), '');
  for (const [name, input] of Object.entries(fields)) {
    setText(document.querySelector(`#${name}-error`), '');
    input.removeAttribute('aria-invalid');
  }
}

// showError 让错误靠近对应输入并聚焦；所有远端文字都用 textContent，避免注入 HTML。
function showError(name, message) {
  const field = fields[name];
  const output = document.querySelector(field ? `#${name}-error` : '#form-error');
  setText(output, message);
  if (field) field.setAttribute('aria-invalid', 'true');
  (field ?? output).focus();
}

// setSubmitting 锁定本次提交内容，但仍允许关闭表单；关闭不撤销后端已接收的任务。
function setSubmitting(value) {
  submitting = value;
  for (const field of Object.values(fields)) field.disabled = value;
  document.querySelector('#submit-add').disabled = value || directoryPending;
  document.querySelector('#choose-directory').disabled = value || directoryPending;
  setText(document.querySelector('#submit-add'), value ? '正在校验…' : '开始下载');
  setText(document.querySelector('#cancel-add'), value ? '关闭表单' : '取消');
  setText(document.querySelector('#submit-status'), value ? '正在校验下载源。可以关闭此表单；已接收的任务会继续创建。' : '');
  form.setAttribute('aria-busy', String(value));
}

// submitDownload 为一次表单发送稳定幂等键；绑定异常保留此键，重试不会重复创建已接收任务。
async function submitDownload(event) {
  event.preventDefault();
  if (submitting || directoryPending) return;
  clearErrors();
  if (!fields.url.value.trim()) { showError('url', '请输入 HTTP 或 HTTPS 下载链接'); return; }
  if (!fields.directory.value.trim()) { showError('directory', '请选择保存目录'); return; }
  submission ||= crypto.randomUUID();
  const request = { submission, url: fields.url.value.trim(), directory: fields.directory.value.trim(), filename: fields.filename.value };
  setSubmitting(true);
  try {
    const result = await Call.ByName('main.DownloadService.Add', request);
    // 后端明确拒绝后才换幂等键；输入保留，用户可以修改后再次提交。
    if (result.error) {
      submission = '';
      setSubmitting(false);
      showError(result.field, result.error);
      // 校验期间可以关闭表单；迟到错误仍需在主窗口可见，输入继续保留供修正。
      if (!dialog.open) showFeedback(result.error);
      return;
    }
    selectTask(result.id);
    submission = '';
    fields.url.value = '';
    fields.filename.value = '';
    dialog.close();
    showFeedback('任务已创建。', false);
  } catch {
    // 调用失败可能只是响应丢失，保留相同键可安全重试，不向页面暴露原始 URL。
    setSubmitting(false);
    showError('form', '未能确认提交结果，请重试。相同提交不会重复创建任务。');
    if (!dialog.open) showFeedback('未能确认提交结果，请重新打开新增窗口重试。');
  } finally {
    setSubmitting(false);
    if (!dialog.open) document.querySelector('#add').focus();
    // 提交完成主动读取一次最新版本；持续下载进度由后端限频推送。
    refresh();
  }
}

// chooseDirectory 取消选择保持原值；选择器打开期间禁止提交，避免保存到旧目录。
async function chooseDirectory() {
  directoryPending = true;
  setSubmitting(submitting);
  try {
    const directory = await Call.ByName('main.DownloadService.ChooseDirectory', fields.directory.value);
    if (directory) { fields.directory.value = directory; submission = ''; }
  } catch { showError('directory', '目录选择器未能打开，请重新选择或输入完整路径'); }
  finally { directoryPending = false; setSubmitting(submitting); }
}

// openDetails 通过任务身份打开唯一原生详情窗口，不用当前行序号关联任务。
async function openDetails() {
  const task = visibleSelection(snapshot.tasks, filter, selectedID);
  if (!task || openingDetails || snapshot.closing) return;
  openingDetails = true;
  renderControls();
  // 选择与打开共用顺序队列；快速双击或键盘切换不能让早发的绑定调用最后覆盖新选择。
  detailCommands = detailCommands.catch(() => {}).then(() => {
    if (visibleSelection(snapshot.tasks, filter, selectedID)?.id === task.id) return Call.ByName('main.WindowService.OpenTaskDetails', task.id);
  });
  try { await detailCommands; }
  catch { showFeedback('无法打开详情，请重试。'); }
  finally { openingDetails = false; renderControls(); }
}

// selectTask 保留主列表选择，并让已存在的详情跟随；尚未打开详情时后端不会创建窗口。
function selectTask(id) {
  selectedID = id;
  renderRows();
  // 排队期间已被后续选择替代的操作不必发送，剩余调用按用户操作顺序串行完成。
  detailCommands = detailCommands.catch(() => {}).then(() => {
    if (selectedID === id) return Call.ByName('main.WindowService.SelectTaskDetails', id);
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
  for (let index = 0; index < 6; index++) row.append(document.createElement('td'));
  // 点击选择与双击详情分离；键盘 Enter 同样可以打开所选任务。
  row.addEventListener('click', () => selectTask(task.id));
  row.addEventListener('dblclick', openDetails);
  row.addEventListener('keydown', event => {
    if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); selectTask(task.id); if (event.key === 'Enter') openDetails(); }
    else navigateRows(event, task.id);
  });
  document.querySelector('#tasks').append(row);
  rows.set(task.id, row);
  return row;
}

// renderRows 更新有限频率快照的文字，不替换整张表；100% 进度不覆盖“合并中”事实。
function renderRows() {
  const position = { top: tableArea.scrollTop, left: tableArea.scrollLeft };
  let visible = 0;
  const selected = visibleSelection(snapshot.tasks, filter, selectedID);
  const tabStop = selected?.id ?? snapshot.tasks.find(task => matchesFilter(task, filter))?.id;
  for (const task of snapshot.tasks) {
    const row = rows.get(task.id) ?? createRow(task);
    row.hidden = !matchesFilter(task, filter);
    if (!row.hidden) visible++;
    row.tabIndex = !row.hidden && task.id === tabStop ? 0 : -1;
    row.classList.toggle('selected', task.id === selectedID);
    row.setAttribute('aria-selected', String(task.id === selectedID));
    row.setAttribute('aria-label', `${task.filename}，${taskState(task)}`);
    // 文件名和错误来自网络，按纯文本渲染，完整路径放入提示便于确认保存位置。
    const values = [task.filename, taskState(task), bytes(task.size), `${(task.downloaded / task.size * 100).toFixed(1)}%`, `${bytes(task.speed)}/s`, remaining(task.remaining)];
    values.forEach((value, index) => setText(row.children[index], value));
    row.children[0].title = `${task.directory}\\${task.filename}`;
    row.children[1].title = task.error || task.notice || taskState(task);
  }
  setText(document.querySelector('#visible-count'), `${visible} 个任务`);
  const empty = document.querySelector('.empty-state');
  empty.hidden = visible > 0;
  setText(empty.querySelector('h2'), snapshot.tasks.length ? '此分类暂无任务' : '还没有下载任务');
  setText(empty.querySelector('p'), snapshot.tasks.length ? '可以切换分类查看其他任务，或添加新的下载链接。' : '添加 HTTP 或 HTTPS 链接，开始下载文件。');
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
  setText(document.querySelector('#status'), snapshot.storageError ? '保存失败，等待重试' : snapshot.closing ? '正在停止并保存…' : '就绪');
  for (const id of ['add', 'empty-add']) document.querySelector(`#${id}`).disabled = snapshot.closing || Boolean(snapshot.storageError);
  if (snapshot.storageError) showFeedback(`任务保存失败：${snapshot.storageError}。请检查磁盘后重试关闭保存。`);
}

// refresh 只发起合并后的单次读取；推送和回执共用版本校验，不能把旧进度覆盖回来。
function refresh() { return listRefresh.refresh(); }

// updateVisibility 只在可见性变化时通知后端；失败仍能继续接收正常频率的真实快照。
function updateVisibility() {
  Call.ByName('main.DownloadService.SetListHidden', document.hidden).catch(() => {});
}

document.querySelector('#add').addEventListener('click', openAdd);
document.querySelector('#empty-add').addEventListener('click', openAdd);
document.querySelector('#details').addEventListener('click', openDetails);
document.querySelector('#locate').addEventListener('click', locateCompleted);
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
// 原生关闭不经过前端按钮；先给出即时反馈，后续真实快照及失败通知会覆盖临时状态。
const stopShutdownListener = Events.On('downloads:shutdown', () => {
  snapshot.closing = true;
  render();
});
const stopChangeListener = Events.On('downloads:changed', () => refresh());
const stopSnapshotListener = Events.On('downloads:snapshot', event => listRefresh.accept(event.data));
document.addEventListener('visibilitychange', updateVisibility);
window.addEventListener('pagehide', () => {
  listRefresh.dispose();
  stopShutdownListener();
  stopChangeListener();
  stopSnapshotListener();
  document.removeEventListener('visibilitychange', updateVisibility);
});
if (document.hidden) updateVisibility();
refresh();
