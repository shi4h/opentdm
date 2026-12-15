import { installPlayback, isMedia } from './playback.js';
import { desktop } from './bridge/desktop.js';
import { createWindowLifecycle } from './bridge/lifecycle.js';
import { bytes, remaining, taskState, retryNotice, transferMetrics } from './format.js';
import { matchesFilter } from './list-model.js';
import { createListRefresh } from './list-refresh.js';
import { setText, setProperty, setAttribute } from './dom-text.js';
import { controlPresentation } from './control-presentation.js';
import { applicable } from './control-model.js';
import { installHFCredentials } from './hf-credentials.js';
import { installDrive, installGroups } from './cloud-files.js';
import { installCloudPanel } from './cloud-panel.js';
import { installScheduling } from './scheduling.js';
import { installConnectionsDialog } from './connections.js';
import { installRenewDialog } from './renew-source.js';
import { installAddForm } from './add-form.js';
import { createControlSelection } from './control-model.js';
import { installBatchControls } from './batch-controls.js';
import { installBtController } from './bt.js';
import { btStateLabel, btPercent } from './bt-model.js';
import { unifiedSummary, filterUnifiedItems, fileCategory, stateTone } from './unified-model.js';
import { initTheme } from './theme.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

// 纯安全 SVG 构造器，不拼接 HTML 字符串
function createSvgIcon(paths, size = 16) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 20 20');
  svg.setAttribute('width', String(size));
  svg.setAttribute('height', String(size));
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.75');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  for (const spec of paths) {
    const el = document.createElementNS(SVG_NS, spec.tag || 'path');
    for (const [k, v] of Object.entries(spec)) {
      if (k !== 'tag') el.setAttribute(k, v);
    }
    svg.append(el);
  }
  return svg;
}

const ICONS = {
  bt: [
    { tag: 'circle', cx: '6', cy: '6', r: '2.2' },
    { tag: 'circle', cx: '14', cy: '6', r: '2.2' },
    { tag: 'circle', cx: '10', cy: '14.5', r: '2.2' },
    { d: 'M7.9 7.2 12.1 7.2M7 8l2.2 4.6M13 8l-2.2 4.6' },
  ],
  video: [
    { tag: 'rect', x: '3', y: '4.5', width: '14', height: '11', rx: '2' },
    { d: 'm8.5 7.8 4.2 2.2-4.2 2.2V7.8Z' },
  ],
  audio: [
    { d: 'M8 14.5V6.5l8-1.5v8' },
    { tag: 'circle', cx: '6', cy: '14.5', r: '2' },
    { tag: 'circle', cx: '14', cy: '13', r: '2' },
  ],
  archive: [
    { tag: 'rect', x: '3.5', y: '4', width: '13', height: '12', rx: '2' },
    { d: 'M10 4v12M8.5 7h3M8.5 10h3M8.5 13h3' },
  ],
  model: [
    { d: 'M10 3 16 6.5v7L10 17l-6-3.5v-7L10 3Z' },
    { d: 'M10 10 16 6.5M10 10 4 6.5M10 10v7' },
  ],
  disk: [
    { tag: 'circle', cx: '10', cy: '10', r: '6.8' },
    { tag: 'circle', cx: '10', cy: '10', r: '2.1' },
  ],
  app: [
    { tag: 'rect', x: '3.5', y: '3.5', width: '5.5', height: '5.5', rx: '1.2' },
    { tag: 'rect', x: '11', y: '3.5', width: '5.5', height: '5.5', rx: '1.2' },
    { tag: 'rect', x: '3.5', y: '11', width: '5.5', height: '5.5', rx: '1.2' },
    { tag: 'rect', x: '11', y: '11', width: '5.5', height: '5.5', rx: '1.2' },
  ],
  image: [
    { tag: 'rect', x: '3', y: '4', width: '14', height: '12', rx: '2' },
    { tag: 'circle', cx: '7.5', cy: '8', r: '1.2' },
    { d: 'm4 14 3.8-3.6 2.7 2.4 2.5-2.2L16 14' },
  ],
  doc: [
    { d: 'M6 3.5h5.5L15 7v9.5a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-12a1 1 0 0 1 1-1Z' },
    { d: 'M11.5 3.5V7H15M7.5 10.5h5M7.5 13.5h3.5' },
  ],
  file: [
    { d: 'M6 3.5h5.5L15 7v9.5a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-12a1 1 0 0 1 1-1Z' },
    { d: 'M11.5 3.5V7H15' },
  ],
  pause: [
    { tag: 'rect', x: '5.5', y: '4.5', width: '3', height: '11', rx: '0.8' },
    { tag: 'rect', x: '11.5', y: '4.5', width: '3', height: '11', rx: '0.8' },
  ],
  play: [{ d: 'm6.5 4.8 8.5 5.2-8.5 5.2V4.8Z' }],
  retry: [{ d: 'M15.5 10a5.5 5.5 0 1 1-1.6-3.9M15.5 4.5v3.2h-3.2' }],
  link: [{ d: 'm8 12 4-4m-3-2 2-2a3.54 3.54 0 0 1 5 5l-2 2m-3 3-2 2a3.54 3.54 0 0 1-5-5l2-2' }],
  folder: [{ d: 'M3.5 6a1.5 1.5 0 0 1 1.5-1.5h3.3l1.7 1.8H15a1.5 1.5 0 0 1 1.5 1.5v6.7A1.5 1.5 0 0 1 15 16H5a1.5 1.5 0 0 1-1.5-1.5V6Z' }],
  info: [
    { tag: 'circle', cx: '10', cy: '10', r: '6.8' },
    { d: 'M10 9.2v4.2M10 6.7h.01' },
  ],
  sliders: [
    { d: 'M4 6.5h12M4 13.5h12' },
    { tag: 'circle', cx: '8', cy: '6.5', r: '1.6' },
    { tag: 'circle', cx: '12.5', cy: '13.5', r: '1.6' },
  ],
  trash: [
    { d: 'M4.5 6h11M8 6V4.5a1 1 0 0 1 1-1h2a1 1 0 0 1 1 1V6m-5.5 0 .7 9.6a1 1 0 0 0 1 .9h3.6a1 1 0 0 0 1-.9L13.5 6' },
  ],
  receipt: [
    { d: 'M5.5 3.5h9a1 1 0 0 1 1 1v12l-2-1.3-2 1.3-2-1.3-2 1.3-2-1.3-1 .7V4.5a1 1 0 0 1 1-1Z' },
    { d: 'M8 7.5h4M8 10.5h4' },
  ],
  tracker: [
    { tag: 'circle', cx: '10', cy: '10', r: '2.2' },
    { d: 'M5.5 5.5a6.4 6.4 0 0 0 0 9M14.5 5.5a6.4 6.4 0 0 1 0 9' },
  ],
};

// 主题初始化与侧栏快捷切换
const themeToggleLabel = document.querySelector('#theme-toggle-label');
let settingsModal;
const theme = initTheme((_pref, resolved) => {
  if (themeToggleLabel) setText(themeToggleLabel, resolved === 'dark' ? '浅色外观' : '深色外观');
  settingsModal?.syncThemeButtons();
});
if (themeToggleLabel) {
  setText(themeToggleLabel, document.documentElement.dataset.theme === 'dark' ? '浅色外观' : '深色外观');
}
document.querySelector('#theme-toggle')?.addEventListener('click', () => theme.toggle());

// Toast 浮层提示（瞬态反馈不挤占主任务区）
const toastRegion = document.querySelector('#toast-region');
let lastToastKey = '';
let lastToastAt = 0;
function showFeedback(message, error = true) {
  const clean = String(message || '').trim();
  if (!clean) return;
  const now = Date.now();
  const key = `${error ? 'E' : 'S'}:${clean}`;
  if (key === lastToastKey && now - lastToastAt < 1200) return;
  lastToastKey = key;
  lastToastAt = now;

  const toast = document.createElement('div');
  toast.className = `toast ${error ? 'error' : 'success'}`;
  toast.setAttribute('role', error ? 'alert' : 'status');
  const dot = document.createElement('span');
  dot.className = 'toast-dot';
  dot.setAttribute('aria-hidden', 'true');
  const text = document.createElement('span');
  text.className = 'toast-text';
  text.textContent = clean;
  const close = document.createElement('button');
  close.type = 'button';
  close.className = 'icon-btn toast-close';
  close.setAttribute('aria-label', '关闭提示');
  close.textContent = '×';
  const dismiss = () => toast.remove();
  close.addEventListener('click', dismiss);
  toast.append(dot, text, close);
  toastRegion.append(toast);
  while (toastRegion.children.length > 4) toastRegion.firstElementChild.remove();
  setTimeout(dismiss, error ? 6500 : 3800);
}

const taskListEl = document.querySelector('#tasks');
const tableArea = document.querySelector('#task-scroll');
const cards = new Map();
let selectedUID = '';
let filter = '全部任务';
let protocolFilter = 'all';
let searchQuery = '';
let snapshot = { tasks: [], closing: false, defaultDirectory: '', storageError: '' };
let available = false;
let disposed = false;
let serviceMessage = '下载与任务服务尚未接入。';
let refreshFailed = false;
let shutdownPhase;
let detailCommands = Promise.resolve();
let openingDetails = false;
let locatingID = '';
let visibleItems = [];
const scrollPositions = new Map();
const pendingActions = new Map();
const checked = createControlSelection();

const batchControls = installBatchControls({
  call: desktop.controlTasks,
  refresh,
  changed: () => render(),
});

const listRefresh = createListRefresh({
  read: desktop.readTaskList,
  render: view => {
    snapshot = view;
    if (shutdownPhase) snapshot.closing = true;
    if (refreshFailed) refreshFailed = false;
    render();
  },
  onError: error => {
    if (error?.code === 'NOT_READY') { available = false; serviceMessage = error.message; render(); return; }
    if (!refreshFailed) showFeedback('暂时无法读取任务状态，正在重新连接…', true);
    refreshFailed = true;
  },
});

const btController = installBtController({
  btList: desktop.btList,
  btControl: desktop.btControl,
  btReceipt: desktop.btReceipt,
  btTrackers: desktop.btTrackers,
  onBtChanged: desktop.onBtChanged,
  isClosing: () => snapshot.closing || !available,
  onChange: () => render(),
  feedback: showFeedback,
});

const connectionsDialog = installConnectionsDialog({
  call: desktop.setTaskConnections,
  isClosing: () => snapshot.closing || !available,
  changed: result => {
    showFeedback(result.error || result.notice || '并发设置已更新。', Boolean(result.error));
    refresh();
  },
});

function refresh() { return listRefresh.refresh(); }

function standardTaskById(id) {
  return snapshot.tasks.find(item => item.id === id);
}

async function controlSingleTask(task, action) {
  if (!task || pendingActions.has(task.id) || task.operation || batchControls.busy || snapshot.closing || snapshot.storageError) return;
  pendingActions.set(task.id, action);
  render();
  showFeedback(
    action === 'Pause'
      ? '正在停止传输并保存断点…'
      : task.restart && task.downloaded < task.size
        ? '正在校验下载源；本任务将从头下载。'
        : '正在校验断点…',
    false,
  );
  refresh();
  try {
    const operation = { Pause: desktop.pauseTask, Resume: desktop.resumeTask, Retry: desktop.retryTask }[action];
    const result = await operation({ id: task.id });
    showFeedback(
      result.error || result.notice || (action === 'Retry' ? '已接收重试，沿用原任务。' : action === 'Pause' ? '任务已暂停。' : '任务已继续。'),
      Boolean(result.error),
    );
  } catch {
    showFeedback('未能确认操作结果，请查看任务状态后重试。', true);
  } finally {
    pendingActions.delete(task.id);
    refresh();
  }
}

async function runBatchAction(action) {
  const targets = checked.visible(snapshot.tasks, filter);
  if (!targets.length || batchControls.busy || snapshot.closing || snapshot.storageError || pendingActions.size) return;
  if (action === 'Remove') {
    batchControls.confirmRemoval(targets);
    return;
  }
  await batchControls.run(action, targets);
}

async function locateCompleted(task) {
  if (!task || task.state !== 'completed' || locatingID || snapshot.closing) return;
  locatingID = task.id;
  render();
  try {
    const result = await desktop.revealCompletedFile({ id: task.id });
    showFeedback(result.error || result.notice || '已打开文件所在目录。', Boolean(result.error));
  } catch {
    showFeedback('未能定位完成文件，请重试。', true);
  } finally {
    locatingID = '';
    render();
  }
}

async function openDetailsFor(task) {
  if (!task || openingDetails || snapshot.closing) return;
  selectedUID = `std:${task.id}`;
  openingDetails = true;
  render();
  detailCommands = detailCommands.catch(() => {}).then(() => desktop.openTaskDetails({ id: task.id }));
  try { await detailCommands; }
  catch { showFeedback('无法打开详情，请重试。', true); }
  finally { openingDetails = false; render(); }
}

function selectItem(uid) {
  selectedUID = uid;
  renderList();
  if (uid.startsWith('std:')) {
    const id = uid.slice(4);
    detailCommands = detailCommands.catch(() => {}).then(() => {
      if (selectedUID === uid) return desktop.selectTaskDetails({ id });
    }).catch(() => {
      if (selectedUID === uid) showFeedback('详情切换失败，请重新打开详情。', true);
    });
  }
}

function navigateCards(event, uid) {
  const index = visibleItems.findIndex(item => item.uid === uid);
  if (index < 0 || !visibleItems.length) return;
  const positions = {
    ArrowDown: Math.min(index + 1, visibleItems.length - 1),
    ArrowUp: Math.max(index - 1, 0),
    Home: 0,
    End: visibleItems.length - 1,
  };
  if (!(event.key in positions)) return;
  event.preventDefault();
  const next = visibleItems[positions[event.key]].uid;
  selectItem(next);
  const nextCard = cards.get(next);
  nextCard?.focus({ preventScroll: true });
  nextCard?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

function makeActionButton({ label, icon, title, className = 'row-action', disabled = false, onClick }) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = className;
  btn.disabled = disabled;
  btn.title = title || label;
  btn.setAttribute('aria-label', title || label);
  if (icon) btn.append(createSvgIcon(ICONS[icon], 15));
  if (label) {
    const span = document.createElement('span');
    span.textContent = label;
    btn.append(span);
  }
  btn.addEventListener('click', event => {
    event.stopPropagation();
    onClick();
  });
  return btn;
}

function createCardSkeleton(item) {
  const card = document.createElement('div');
  card.className = 'task-card';
  card.setAttribute('role', 'listitem');
  card.tabIndex = 0;
  card.dataset.uid = item.uid;
  card.dataset.kind = item.kind;

  // 勾选槽（仅常规任务参与批量勾选；BT 保留对齐槽位）
  const checkSlot = document.createElement('div');
  checkSlot.className = 'task-check-slot';
  let checkbox = null;
  if (item.kind === 'standard') {
    checkbox = document.createElement('input');
    checkbox.type = 'checkbox';
    checkbox.className = 'task-checkbox';
    checkbox.tabIndex = -1;
    checkbox.addEventListener('click', event => {
      event.stopPropagation();
      checked.toggle(item.id);
      selectItem(item.uid);
      card.focus({ preventScroll: true });
      renderBatchBar();
    });
    checkSlot.append(checkbox);
  }

  // 图标槽
  const iconBox = document.createElement('div');
  iconBox.className = 'task-icon';
  const cat = item.kind === 'bt' ? 'bt' : fileCategory(item.name);
  iconBox.dataset.cat = cat;
  iconBox.append(createSvgIcon(ICONS[cat] || ICONS.file, 19));

  // 中间主体
  const body = document.createElement('div');
  body.className = 'task-body';

  const titleRow = document.createElement('div');
  titleRow.className = 'task-title-row';
  const nameEl = document.createElement('span');
  nameEl.className = 'task-name';
  titleRow.append(nameEl);

  if (item.kind === 'bt') {
    const btPill = document.createElement('span');
    btPill.className = 'protocol-pill bt';
    btPill.textContent = 'BT';
    titleRow.append(btPill);
  }

  const stateBadge = document.createElement('span');
  stateBadge.className = 'state-badge';
  titleRow.append(stateBadge);

  const track = document.createElement('div');
  track.className = 'task-progress-track';
  const fill = document.createElement('div');
  fill.className = 'task-progress-fill';
  track.append(fill);

  const metaRow = document.createElement('div');
  metaRow.className = 'task-meta-row';
  const metaSize = document.createElement('span');
  const metaPercent = document.createElement('span');
  metaPercent.className = 'task-meta-strong';
  const metaExtra = document.createElement('span');
  const metaNote = document.createElement('span');
  metaNote.className = 'task-note-inline';
  metaRow.append(metaSize, metaPercent, metaExtra, metaNote);

  body.append(titleRow, track, metaRow);

  // 右侧行内操作区
  const actions = document.createElement('div');
  actions.className = 'task-actions';

  card.append(checkSlot, iconBox, body, actions);

  card.addEventListener('click', () => selectItem(item.uid));
  card.addEventListener('dblclick', event => {
    if (event.target.closest('button, input, label')) return;
    if (item.kind === 'standard') {
      const latest = standardTaskById(item.id);
      if (latest) openDetailsFor(latest);
    } else {
      const latest = btController.getRows().find(r => r.id === item.id);
      if (latest?.state === 'completed') btController.showReceipt(latest, 0);
    }
  });
  card.addEventListener('keydown', event => {
    if (event.target.closest('button, input')) return;
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'a') {
      event.preventDefault();
      checked.selectVisible(snapshot.tasks, filter, true);
      render();
    } else if (event.key === ' ' && item.kind === 'standard') {
      event.preventDefault();
      checked.toggle(item.id);
      selectItem(item.uid);
      renderBatchBar();
    } else if (event.key === 'Enter') {
      event.preventDefault();
      if (item.kind === 'standard') {
        const latest = standardTaskById(item.id);
        if (latest) openDetailsFor(latest);
      } else {
        const latest = btController.getRows().find(r => r.id === item.id);
        if (latest?.state === 'completed') btController.showReceipt(latest, 0);
      }
    } else {
      navigateCards(event, item.uid);
    }
  });

  card._refs = { checkbox, iconBox, nameEl, stateBadge, fill, metaSize, metaPercent, metaExtra, metaNote, actions };
  card._actionSig = '';
  cards.set(item.uid, card);
  return card;
}

function updateStandardCard(card, task) {
  const { checkbox, nameEl, stateBadge, fill, metaSize, metaPercent, metaExtra, metaNote, actions } = card._refs;
  const metrics = transferMetrics(task);
  const stateLabel = taskState(task);
  const tone = stateTone({ kind: 'standard', task });
  const pending = pendingActions.get(task.id) || '';
  const locked = Boolean(pending || task.operation || batchControls.busy || snapshot.closing || snapshot.storageError);

  setProperty(checkbox, 'checked', checked.has(task.id));
  setAttribute(checkbox, 'aria-label', `勾选 ${task.filename}`);
  card.classList.toggle('batch-selected', checked.has(task.id));
  setAttribute(card, 'aria-label', `${task.filename}，${stateLabel}`);

  setText(nameEl, task.filename);
  setProperty(nameEl, 'title', `${task.directory}\\${task.filename}`);
  setText(stateBadge, stateLabel);
  setAttribute(stateBadge, 'data-tone', tone);
  setProperty(stateBadge, 'title', task.error || task.notice || stateLabel);

  const width = `${metrics.percent.toFixed(1)}%`;
  if (fill.style.width !== width) fill.style.width = width;
  setAttribute(fill, 'data-tone', tone);
  setAttribute(fill, 'data-active', String(task.state === 'downloading' && !task.operation && !(task.retry?.waiting > 0)));

  setText(metaSize, task.size > 0 ? `${bytes(task.downloaded)} / ${bytes(task.size)}` : bytes(task.downloaded));
  setText(metaPercent, `${metrics.percent.toFixed(1)}%`);

  const extraParts = [];
  if (task.state === 'downloading' && metrics.speed > 0) extraParts.push(`${bytes(metrics.speed)}/s`);
  if (task.state === 'downloading' && metrics.remaining >= 0) extraParts.push(`剩余 ${remaining(metrics.remaining)}`);
  setText(metaExtra, extraParts.join(' · '));
  setProperty(metaExtra, 'hidden', extraParts.length === 0);

  const inlineNote = task.removing
    ? task.notice || '删除未完成，可重试删除；最终文件会保留。'
    : retryNotice(task)
      || (task.state === 'failed' ? `${task.errorStage || '失败'}：${task.error}` : task.notice)
      || (task.state === 'paused' && task.restart ? '不支持断点续传，继续将从头下载' : '');
  setText(metaNote, inlineNote);
  setProperty(metaNote, 'hidden', !inlineNote);
  metaNote.classList.toggle('danger', tone === 'danger');

  const sig = [
    task.state, task.operation, task.removing, pending, locked, task.canRenew, task.connections,
    openingDetails, locatingID === task.id, snapshot.closing, snapshot.storageError,
    pendingActions.size > 0, batchControls.busy, task.restart,
  ].join('|');

  if (card._actionSig !== sig) {
    card._actionSig = sig;
    actions.replaceChildren();
    if (isMedia(task.filename) && !task.removing && task.state !== 'queued') {
      actions.append(makeActionButton({
        icon: 'video', title: '播放', disabled: locked,
        onClick: () => playback.open(standardTaskById(task.id)),
      }));
    }
    if (['queued', 'downloading'].includes(task.state)) {
      actions.append(makeActionButton({
        label: pending === 'Pause' || task.operation === 'pausing' ? '暂停中…' : '暂停',
        icon: 'pause',
        className: 'row-action primary-soft',
        disabled: locked,
        onClick: () => controlSingleTask(standardTaskById(task.id), 'Pause'),
      }));
    } else if (task.state === 'paused') {
      actions.append(makeActionButton({
        label: pending === 'Resume' || task.operation === 'checking' ? '校验中…' : '继续',
        icon: 'play',
        title: task.restart && task.downloaded < task.size ? '不支持安全续传，继续将从头下载' : '校验断点并继续下载',
        className: 'row-action primary-soft',
        disabled: locked,
        onClick: () => controlSingleTask(standardTaskById(task.id), 'Resume'),
      }));
    } else if (task.state === 'failed') {
      actions.append(makeActionButton({
        label: pending === 'Retry' || task.operation === 'checking' ? '校验中…' : '重试',
        icon: 'retry',
        className: 'row-action primary-soft',
        disabled: locked || !applicable(task, 'Retry'),
        onClick: () => controlSingleTask(standardTaskById(task.id), 'Retry'),
      }));
    } else if (task.state === 'completed') {
      actions.append(makeActionButton({
        label: locatingID === task.id ? '定位中…' : '打开目录',
        icon: 'folder',
        className: 'row-action primary-soft',
        disabled: locked || Boolean(locatingID),
        onClick: () => locateCompleted(standardTaskById(task.id)),
      }));
    }

    actions.append(makeActionButton({
      icon: 'info',
      title: '查看下载详情与分块进度',
      disabled: openingDetails || snapshot.closing,
      onClick: () => openDetailsFor(standardTaskById(task.id)),
    }));

    if (task.group && ['paused', 'failed'].includes(task.state)) {
      actions.append(makeActionButton({
        icon: 'link', title: '切换网盘账号', disabled: locked,
        onClick: () => {
          const current = standardTaskById(task.id);
          if (current) openDrive({ task: current, done: () => { showFeedback('账号已核对，请继续或重试任务。', false); refresh(); } });
        },
      }));
    }
    if (task.canRenew) {
      actions.append(makeActionButton({
        icon: 'link', title: '更换下载地址', disabled: locked,
        onClick: () => renewDialog.openFor(standardTaskById(task.id)),
      }));
    }
    if (!['completed', 'finalizing'].includes(task.state)) {
      actions.append(makeActionButton({
        icon: 'sliders',
        title: `并发设置（当前上限 ${task.connections} 路）`,
        disabled: locked,
        onClick: () => connectionsDialog.openFor(standardTaskById(task.id)),
      }));
    }

    actions.append(makeActionButton({
      icon: 'trash',
      label: task.operation === 'removeFailed' ? '重试删除' : '',
      title: task.operation === 'removeFailed' ? '重试删除任务（保留最终文件）' : '删除任务（保留最终文件）',
      className: 'row-action danger-icon',
      disabled: Boolean(batchControls.busy || snapshot.closing || snapshot.storageError || pendingActions.size > 0 || !applicable(task, 'Remove')),
      onClick: () => {
        const latest = standardTaskById(task.id);
        if (latest) batchControls.confirmRemoval([latest]);
      },
    }));
  }
}

function updateBtCard(card, row) {
  const { nameEl, stateBadge, fill, metaSize, metaPercent, metaExtra, metaNote, actions } = card._refs;
  const label = btStateLabel(row);
  const percent = btPercent(row);
  const tone = stateTone({ kind: 'bt', bt: row });
  const closing = snapshot.closing || !available;
  const pending = btController.isPending(row.id);
  const busy = pending || closing || row.state === 'removing';

  setAttribute(card, 'aria-label', `BT 任务 ${row.name}，${label}`);
  setText(nameEl, row.name);
  setProperty(nameEl, 'title', `${row.name}（InfoHash: ${row.infoHash}）`);
  setText(stateBadge, label);
  setAttribute(stateBadge, 'data-tone', tone);
  if (row.error) setProperty(stateBadge, 'title', row.error);

  const width = `${percent.toFixed(1)}%`;
  if (fill.style.width !== width) fill.style.width = width;
  setAttribute(fill, 'data-tone', tone);
  setAttribute(fill, 'data-active', String(row.state === 'downloading'));

  setText(metaSize, `${bytes(row.saved)} / ${bytes(row.total)}`);
  setText(metaPercent, `${percent.toFixed(1)}%`);
  setText(metaExtra, `已选 ${row.selectedFiles} / ${row.files} 个文件`);
  setProperty(metaExtra, 'hidden', false);

  setText(metaNote, row.error || '');
  setProperty(metaNote, 'hidden', !row.error);
  metaNote.classList.toggle('danger', Boolean(row.error));

  const sig = [row.state, row.seed, row.generation, pending, closing].join('|');
  if (card._actionSig !== sig) {
    card._actionSig = sig;
    actions.replaceChildren();

    const seedLabel = document.createElement('label');
    seedLabel.className = 'bt-seed-chip';
    seedLabel.title = '下载完成后是否继续做种上传';
    const seedBox = document.createElement('input');
    seedBox.type = 'checkbox';
    seedBox.checked = row.seed;
    seedBox.disabled = busy;
    seedBox.setAttribute('aria-label', `完成后做种：${row.name}`);
    seedBox.addEventListener('click', event => event.stopPropagation());
    seedBox.addEventListener('change', () => {
      const latest = btController.getRows().find(r => r.id === row.id);
      if (latest) btController.runControl(latest, seedBox.checked ? 'seed' : 'unseed');
    });
    const seedText = document.createElement('span');
    seedText.textContent = '做种';
    seedLabel.append(seedBox, seedText);
    actions.append(seedLabel);
    actions.append(makeActionButton({
      icon: 'video', title: '选择文件播放', disabled: busy,
      onClick: () => playback.open(btController.getRows().find(r => r.id === row.id), true),
    }));

    if (row.state === 'downloading') {
      actions.append(makeActionButton({
        label: '暂停',
        icon: 'pause',
        className: 'row-action primary-soft',
        disabled: busy,
        onClick: () => {
          const latest = btController.getRows().find(r => r.id === row.id);
          if (latest) btController.runControl(latest, 'pause');
        },
      }));
    } else if (row.state === 'paused' || row.state === 'failed') {
      actions.append(makeActionButton({
        label: row.state === 'failed' ? '重试' : '继续',
        icon: row.state === 'failed' ? 'retry' : 'play',
        className: 'row-action primary-soft',
        disabled: busy,
        onClick: () => {
          const latest = btController.getRows().find(r => r.id === row.id);
          if (latest) btController.runControl(latest, 'start');
        },
      }));
    }

    if (row.state === 'paused' || row.state === 'failed') {
      actions.append(makeActionButton({
        icon: 'tracker',
        title: 'Tracker 管理',
        disabled: busy,
        onClick: () => {
          const latest = btController.getRows().find(r => r.id === row.id);
          if (latest) btController.openTrackers(latest);
        },
      }));
    }

    if (row.state === 'completed') {
      actions.append(makeActionButton({
        label: '文件回执',
        icon: 'receipt',
        className: 'row-action primary-soft',
        disabled: busy,
        onClick: () => {
          const latest = btController.getRows().find(r => r.id === row.id);
          if (latest) btController.showReceipt(latest, 0);
        },
      }));
    }

    actions.append(makeActionButton({
      icon: 'trash',
      label: row.state === 'removing' ? '重试删除' : '',
      title: row.state === 'removing' ? '重试删除 BT 任务' : '删除 BT 任务',
      className: 'row-action danger-icon',
      disabled: pending || closing,
      onClick: () => {
        const latest = btController.getRows().find(r => r.id === row.id);
        if (latest) btController.openDeleteDialog(latest);
      },
    }));
  }
}

function renderBatchBar() {
  const targets = checked.visible(snapshot.tasks, filter);
  const visibleStandard = snapshot.tasks.filter(task => matchesFilter(task, filter)).length;
  const bar = document.querySelector('#batch-bar');
  const hasAnyChecked = checked.size > 0;
  setProperty(bar, 'hidden', !hasAnyChecked);
  taskListEl.classList.toggle('has-selection', hasAnyChecked);
  if (!hasAnyChecked) return;

  const all = document.querySelector('#select-visible');
  setProperty(all, 'checked', visibleStandard > 0 && targets.length === visibleStandard);
  setProperty(all, 'indeterminate', targets.length > 0 && targets.length < visibleStandard);
  setProperty(all, 'disabled', !visibleStandard || snapshot.closing);

  const hiddenCount = checked.size - targets.length;
  setText(
    document.querySelector('#selection-summary'),
    hiddenCount > 0 ? `已选 ${targets.length} 项（另有 ${hiddenCount} 项在其他分类）` : `已选 ${targets.length} 项`,
  );

  const actions = controlPresentation({
    task: null,
    targets,
    pending: '',
    busy: batchControls.busy,
    hasPending: pendingActions.size > 0,
    closing: snapshot.closing,
    storageError: snapshot.storageError,
  });
  for (const [action, state] of Object.entries(actions)) {
    const button = document.getElementById(action.toLowerCase());
    if (!button) continue;
    setText(button, state.text);
    setProperty(button, 'disabled', state.disabled);
    if (state.title !== undefined) setProperty(button, 'title', state.title);
  }
}

const groupRows = installGroups(renderList, (action, id) => {
  if (batchControls.busy || snapshot.closing || snapshot.storageError || pendingActions.size) return;
  const tasks = snapshot.tasks.filter(task => task.group === id && applicable(task, action));
  if (action === 'Remove') batchControls.confirmRemoval(tasks);
  else batchControls.run(action, tasks);
});

function renderList() {
  const scrollTop = tableArea.scrollTop;
  checked.reconcile(snapshot.tasks);

  const btRows = btController.getRows();
  const existingUids = new Set([
    ...snapshot.tasks.map(task => `std:${task.id}`),
    ...btRows.map(row => `bt:${row.id}`),
  ]);

  for (const [uid, card] of cards) {
    if (!existingUids.has(uid)) {
      if (card.contains(document.activeElement)) document.querySelector('[data-filter][aria-current]')?.focus();
      card.remove();
      cards.delete(uid);
    }
  }
  if (selectedUID && !existingUids.has(selectedUID)) selectedUID = '';

  visibleItems = filterUnifiedItems({
    standardTasks: snapshot.tasks,
    btRows,
    filter,
    protocol: btRows.length ? protocolFilter : 'all',
    query: searchQuery,
  });

  const visibleCount = visibleItems.length;
  const ordered = groupRows(snapshot.tasks, visibleItems, Boolean(batchControls.busy || snapshot.closing || snapshot.storageError || pendingActions.size));
  visibleItems = ordered.filter(item => !item.header);
  const visibleUidSet = new Set(visibleItems.map(item => item.uid));
  for (const [uid, card] of cards) {
    if (!visibleUidSet.has(uid)) setProperty(card, 'hidden', true);
  }

  const tabStop = visibleItems.some(item => item.uid === selectedUID) ? selectedUID : visibleItems[0]?.uid;

  let order = 0;
  for (const item of ordered) {
    if (item.header) {
      if (!item.header.isConnected) taskListEl.append(item.header);
      item.header.style.order = order++;
      continue;
    }
    let card = cards.get(item.uid);
    if (!card) {
      card = createCardSkeleton(item);
      taskListEl.append(card);
    }
    card.style.order = order++;
    setProperty(card, 'hidden', false);
    setProperty(card, 'tabIndex', item.uid === tabStop ? 0 : -1);
    card.classList.toggle('selected', item.uid === selectedUID);
    if (item.kind === 'standard') updateStandardCard(card, item.task);
    else updateBtCard(card, item.bt);
  }

  setText(document.querySelector('#visible-count'), String(visibleCount));

  // 空状态文案按真实场景区分：未接入 / 搜索无结果 / 当前分类无任务 / 全局空态
  const empty = document.querySelector('#empty-state');
  const totalAll = snapshot.tasks.length + btRows.length;
  setProperty(empty, 'hidden', visibleCount > 0);
  if (visibleCount === 0) {
    if (!available) {
      setText(document.querySelector('#empty-title'), '下载服务尚未就绪');
      setText(document.querySelector('#empty-desc'), serviceMessage);
    } else if (searchQuery.trim()) {
      setText(document.querySelector('#empty-title'), '未找到匹配的任务');
      setText(document.querySelector('#empty-desc'), `没有名称包含“${searchQuery.trim()}”的任务，试试更换关键词或清空搜索。`);
    } else if (totalAll > 0) {
      setText(document.querySelector('#empty-title'), '当前分类暂无任务');
      setText(document.querySelector('#empty-desc'), '可切换左侧状态分类查看其他任务，或新建下载任务。');
    } else {
      setText(document.querySelector('#empty-title'), '还没有下载任务');
      setText(document.querySelector('#empty-desc'), '粘贴链接、磁力链接或选择本地种子文件，一站式开始高速下载。');
    }
  }

  const focusedCard = document.activeElement?.closest('.task-card');
  if (focusedCard?.hidden) document.querySelector('[data-filter][aria-current]')?.focus({ preventScroll: true });

  tableArea.scrollTop = scrollTop;
  renderBatchBar();
}

function render() {
  const btRows = btController.getRows();
  playback.update();
  // 有 BT 任务时展示轻量“全部 / 常规 / BT”切换，无 BT 时隐藏减少干扰
  const protocolTabs = document.querySelector('#protocol-tabs');
  setProperty(protocolTabs, 'hidden', btRows.length === 0);
  if (btRows.length === 0 && protocolFilter !== 'all') {
    protocolFilter = 'all';
    for (const btn of protocolTabs.querySelectorAll('[data-protocol]')) {
      btn.setAttribute('aria-pressed', String(btn.dataset.protocol === 'all'));
    }
  }

  renderList();

  const summary = unifiedSummary(snapshot.tasks, btRows);
  for (const button of document.querySelectorAll('[data-filter]')) {
    setText(button.querySelector('.nav-count'), String(summary.counts[button.dataset.filter] ?? 0));
  }
  setText(document.querySelector('#total-count'), `共 ${summary.counts['全部任务']} 个任务`);
  setText(document.querySelector('#active-count'), `下载中 ${summary.counts['下载中']}`);
  setText(document.querySelector('#total-speed'), `${bytes(summary.speed)}/s`);

  const statusText = shutdownPhase === 'saveFailed'
    ? '保存未完成'
    : snapshot.closing
      ? available ? '正在停止并保存…' : '正在关闭…'
      : !available
        ? '服务尚未就绪'
        : snapshot.storageError
          ? '存储异常'
          : '服务正常';
  setText(document.querySelector('#status'), statusText);
  const pill = document.querySelector('#service-pill');
  setAttribute(
    pill,
    'data-state',
    shutdownPhase === 'saveFailed' || snapshot.storageError ? 'error' : !available || snapshot.closing ? 'warn' : 'ok',
  );

  const storageBanner = document.querySelector('#storage-banner');
  setProperty(storageBanner, 'hidden', !snapshot.storageError);
  if (snapshot.storageError) {
    setText(document.querySelector('#storage-banner-text'), `任务保存失败：${snapshot.storageError}。请检查磁盘空间与权限后重试。`);
  }

  const disableAdd = !available || snapshot.closing || Boolean(snapshot.storageError);
  for (const id of ['add', 'empty-add', 'empty-torrent', 'settings-open', 'history-open']) {
    const el = document.querySelector(`#${id}`);
    if (el) setProperty(el, 'disabled', disableAdd);
  }
}

function updateVisibility() {
  desktop.setListVisibility({ hidden: document.hidden }).catch(() => {});
}

// 绑定全局筛选、搜索与批量栏交互
document.querySelectorAll('[data-filter]').forEach(button => button.addEventListener('click', () => {
  scrollPositions.set(filter, tableArea.scrollTop);
  filter = button.dataset.filter;
  document.querySelectorAll('[data-filter]').forEach(item => {
    item.classList.toggle('selected', item === button);
    item.removeAttribute('aria-current');
  });
  button.setAttribute('aria-current', 'page');
  setText(document.querySelector('#filter-title'), filter);
  renderList();
  tableArea.scrollTop = scrollPositions.get(filter) ?? 0;
}));

document.querySelectorAll('[data-protocol]').forEach(button => button.addEventListener('click', () => {
  protocolFilter = button.dataset.protocol;
  document.querySelectorAll('[data-protocol]').forEach(item => {
    item.setAttribute('aria-pressed', String(item === button));
  });
  renderList();
}));

document.querySelector('#task-search').addEventListener('input', event => {
  searchQuery = event.target.value;
  renderList();
});

document.querySelector('#select-visible').addEventListener('change', event => {
  checked.selectVisible(snapshot.tasks, filter, event.target.checked);
  renderList();
});
document.querySelector('#clear-selection').addEventListener('click', () => {
  checked.selectVisible(snapshot.tasks, '全部任务', false);
  renderList();
});
document.querySelector('#pause').addEventListener('click', () => runBatchAction('Pause'));
document.querySelector('#resume').addEventListener('click', () => runBatchAction('Resume'));
document.querySelector('#retry').addEventListener('click', () => runBatchAction('Retry'));
document.querySelector('#remove').addEventListener('click', () => runBatchAction('Remove'));

const openCloud = installCloudPanel(desktop, () => snapshot.closing || !available);
const openDrive = installDrive(desktop, openCloud);
const addForm = installAddForm({
  openDrive,
  addDownload: desktop.addDownload,
  addDownloads: desktop.addDownloads,
  btChooseTorrent: desktop.btChooseTorrent,
  btPreview: desktop.btPreview,
  btAdd: desktop.btAdd,
  chooseDirectory: desktop.chooseDownloadDirectory,
  defaultDirectory: () => snapshot.defaultDirectory,
  isClosing: () => snapshot.closing || !available,
  accepted: id => { selectedUID = `std:${id}`; renderList(); },
  btAccepted: id => { selectedUID = `bt:${id}`; btController.refresh(); },
  feedback: showFeedback,
  refresh,
});

const renewDialog = installRenewDialog({
  call: desktop.renewTaskSource,
  isClosing: () => snapshot.closing || !available,
  add: source => addForm.open({ source }),
  changed: notice => { showFeedback(notice, false); refresh(); },
});

const playback = installPlayback(desktop.playback, showFeedback, {
  lookup: (id, bt) => bt ? btController.getRows().find(row => row.id === id) : standardTaskById(id),
  control: (task, bt, action) => bt
    ? btController.runControl(task, action === 'Pause' ? 'pause' : 'start')
    : controlSingleTask(task, action),
});
settingsModal = installHFCredentials({
  playback,
  openSchedule: installScheduling(desktop.scheduling, showFeedback, () => snapshot.closing || !available),
  openCloud,
  read: desktop.readHfCredentialStatus,
  save: token => desktop.saveHfToken({ token }),
  clear: desktop.clearHfToken,
  isClosing: () => snapshot.closing || !available,
  theme,
});

// 全局快捷键：Ctrl+N 新建下载，Esc 清空搜索或勾选
document.addEventListener('keydown', event => {
  if (document.querySelector('dialog[open]')) return;
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'n') {
    event.preventDefault();
    addForm.open();
  } else if (event.key === 'Escape') {
    const search = document.querySelector('#task-search');
    if (document.activeElement === search && search.value) {
      search.value = '';
      searchQuery = '';
      renderList();
    } else if (checked.size > 0) {
      checked.selectVisible(snapshot.tasks, '全部任务', false);
      renderList();
    }
  }
});

function disposeMain() {
  if (disposed) return;
  disposed = true;
  lifecycle.dispose();
  listRefresh.dispose();
  btController.dispose();
  document.removeEventListener('visibilitychange', updateVisibility);
}

const lifecycle = createWindowLifecycle({
  subscriptions: [
    desktop.onShutdownStarted(reason => {
      if (!reason) playback.shutdown();
      shutdownPhase = reason || 'saving';
      snapshot.closing = true;
      setProperty(document.querySelector('#retry-close'), 'hidden', reason !== 'saveFailed');
      render();
      if (reason === 'saveFailed') showFeedback('保存未完成。请检查磁盘后重试保存退出。', true);
    }),
    desktop.onListInvalidated(() => refresh()),
    desktop.onListSnapshot(
      message => listRefresh.accept(message),
      () => showFeedback('任务快照格式无效，请重新打开窗口。', true),
    ),
  ],
  readInitial: async () => {
    const status = await desktop.readBootstrapStatus();
    if (disposed) return;
    available = status.downloadsReady;
    serviceMessage = status.message;
    render();
    updateVisibility();
    await refresh();
    btController.refresh();
    // 静默读取一次 HF 凭据状态以点亮侧栏设置状态点（失败忽略，不弹报错）
    desktop.readHfCredentialStatus()
      .then(cred => {
        const dot = document.querySelector('#hf-indicator');
        if (dot && !disposed) dot.hidden = !cred.configured;
      })
      .catch(() => {});
  },
  onError: () => showFeedback('桌面监听建立失败，请关闭后重新打开应用。', true),
});

document.querySelector('#retry-close').addEventListener('click', () => {
  desktop.requestAppClose().catch(() => showFeedback('无法重试保存，请再次关闭窗口。', true));
});
document.addEventListener('visibilitychange', updateVisibility);
window.addEventListener('pagehide', disposeMain, { once: true });
render();
