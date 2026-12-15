import { parseConnections } from './connections.js';
import { bytes } from './format.js';
import { setText, setProperty, setAttribute } from './dom-text.js';
import { createBatchDraft } from './batch-model.js';
import { createSubmissionGate } from './submission-gate.js';
import { publicTrackerMagnet, summarizePreviewSelection } from './bt-model.js';
import { cloudNames, detectInputSource } from './unified-model.js';
import { readLastDirectory, saveLastDirectory } from './theme.js';

// installAddForm 将常规单条、常规批量与 BT（磁力 / .torrent）统一到一个新建下载弹窗中。
// 后端仍保持各自严格契约与幂等提交边界，前端根据输入自动分流。
export function installAddForm({
  openDrive,
  addDownload,
  addDownloads,
  btChooseTorrent,
  btPreview,
  btAdd,
  chooseDirectory: selectDirectory,
  defaultDirectory,
  isClosing,
  accepted,
  btAccepted,
  feedback,
  refresh,
}) {
  let dialog;
  let form;
  let fields;
  let submission = '';
  let draft = null;
  let correction = null;
  let directoryPending = false;
  let disposed = false;

  // BT 状态（独立于常规提交闸门，保留原幂等键与未确认锁定语义）
  let btPreviewData = null;
  let btSourceKind = ''; // 'magnet' | 'file' | ''
  let btPreviewedMagnet = '';
  let btSelectedFiles = new Set();
  let btPreviewBusy = false;
  let btSubmitBusy = false;
  let btSubmissionKey = '';
  let btUncertainKey = '';

  const gate = createSubmissionGate({
    invoke: (method, request) => {
      if (method === 'Add') return addDownload(request);
      if (method === 'AddBatch') return addDownloads(request);
      throw new Error('未知新增操作');
    },
    changed: () => renderControls(),
  });

  const element = id => document.getElementById(id);

  function btActive() {
    return btSourceKind === 'file' || Boolean(btPreviewData) || Boolean(btUncertainKey);
  }

  function currentSourceMode() {
    if (btSourceKind === 'file') return 'file';
    if (draft && !correction) return 'batch';
    if (correction) return 'single';
    const detected = detectInputSource(fields?.source?.value || '');
    return detected.kind;
  }

  function locked() {
    const state = gate.state();
    return state.busy || state.uncertain || directoryPending || btPreviewBusy || btSubmitBusy || Boolean(btUncertainKey);
  }

  function ensure() {
    if (dialog) return;
    document.body.append(element('add-template').content.cloneNode(true));
    dialog = element('add-dialog');
    form = element('add-form');
    fields = {
      source: element('source-input'),
      directory: form.elements.directory,
      filename: form.elements.filename,
      connections: form.elements.connections,
    };

    const closeIfIdle = () => {
      if (!btPreviewBusy && !btSubmitBusy && !directoryPending) dialog.close();
    };
    element('cancel-add').addEventListener('click', closeIfIdle);
    element('add-close-x').addEventListener('click', closeIfIdle);
    element('choose-directory').addEventListener('click', chooseDirectory);
    element('add-cloud').addEventListener('click', () => browseCloud(''));
    element('add-choose-torrent').addEventListener('click', chooseTorrentFile);
    element('bt-preview-magnet').addEventListener('click', previewCurrentMagnet);
    element('bt-clear-source').addEventListener('click', clearBtSource);
    element('batch-new').addEventListener('click', newBatch);
    element('batch-result-rows').addEventListener('click', resultAction);
    element('bt-select-all').addEventListener('change', event => {
      if (!btPreviewData || locked()) return;
      btSelectedFiles = event.target.checked ? new Set(btPreviewData.files.map(file => file.index)) : new Set();
      btSubmissionKey = '';
      renderControls();
    });

    for (const chip of form.querySelectorAll('[data-conn-preset]')) {
      chip.addEventListener('click', () => {
        if (locked()) return;
        fields.connections.value = chip.dataset.connPreset;
        submission = '';
        clearErrors();
        renderControls();
      });
    }

    fields.source.addEventListener('input', () => {
      if (locked()) return;
      // 公共发现的授权只适用于当前输入，不能随粘贴或更换来源继承。
      element('bt-public-trackers').checked = false;
      submission = '';
      if (btSourceKind === 'magnet') {
        btPreviewData = null;
        btSourceKind = '';
        btPreviewedMagnet = '';
        btSelectedFiles = new Set();
        btSubmissionKey = '';
      }
      clearErrors();
      renderControls();
    });

    fields.directory.addEventListener('input', () => {
      if (locked()) return;
      submission = '';
      btSubmissionKey = '';
      clearFieldError('directory');
      renderControls();
    });

    fields.filename.addEventListener('input', () => {
      if (!locked()) { submission = ''; clearFieldError('filename'); }
    });

    fields.connections.addEventListener('input', () => {
      if (!locked()) { submission = ''; clearFieldError('connections'); renderControls(); }
    });

    form.addEventListener('submit', submit);

    dialog.addEventListener('close', () => {
      if (dialog.open) return;
      element('bt-public-trackers').checked = false;
      element('add')?.focus();
      if (gate.state().busy) feedback('新增仍在处理；关闭窗口不会取消本次提交。', false);
    });
  }

  function open(options = {}) {
    if (isClosing() || disposed) return;
    ensure();
    // 从换链窗口另建时只预填空白表单，保留尚未提交的草稿与待确认回执。
    if (options.source && !locked() && !draft && !correction && !btActive() && !fields.source.value) {
      fields.source.value = options.source;
      fields.source.dispatchEvent(new Event('input'));
    }
    if (!fields.directory.value) {
      fields.directory.value = readLastDirectory() || defaultDirectory() || '';
    }
    renderResults();
    renderControls();
    dialog.showModal();
    if (options.chooseTorrent && !locked() && !draft && !correction) {
      chooseTorrentFile();
      return;
    }
    (locked() ? element('cancel-add') : btSourceKind === 'file' ? fields.directory : fields.source).focus();
  }

  function clearFieldError(name) {
    const id = name === 'url' || name === 'urls' ? 'source' : name;
    const errEl = element(`${id}-error`);
    if (errEl) setText(errEl, '');
    const field = id === 'source' ? fields?.source : fields?.[id];
    field?.removeAttribute('aria-invalid');
  }

  function clearErrors() {
    setText(element('form-error'), '');
    for (const id of ['source', 'directory', 'filename', 'connections']) clearFieldError(id);
  }

  function showError(name, message) {
    const mapped = name === 'url' || name === 'urls' ? 'source' : name;
    if (mapped === 'filename' || mapped === 'connections') {
      element('advanced-options').open = true;
    }
    const field = mapped === 'source' ? fields.source : fields[mapped];
    const output = field ? element(`${mapped}-error`) : element('form-error');
    setText(output, message);
    if (field) field.setAttribute('aria-invalid', 'true');
    if (dialog.open && !field?.disabled) (field || output).focus();
    if (!dialog.open) feedback(message, true);
  }

  function clearBtSource() {
    if (locked()) return;
    btPreviewData = null;
    btSourceKind = '';
    btPreviewedMagnet = '';
    btSelectedFiles = new Set();
    btSubmissionKey = '';
    btUncertainKey = '';
    clearErrors();
    renderControls();
    fields.source.focus();
  }

  function newBatch() {
    if (locked()) return;
    draft = null;
    correction = null;
    submission = '';
    fields.source.value = '';
    fields.filename.value = '';
    fields.connections.value = '8';
    clearErrors();
    renderResults();
    renderControls();
    fields.source.focus();
  }

  function applyBtPreview(nextPreview, kind, magnetText) {
    btPreviewData = nextPreview;
    btSourceKind = kind;
    btPreviewedMagnet = kind === 'magnet' ? magnetText : '';
    btSelectedFiles = new Set(nextPreview.files.map(file => file.index));
    btSubmissionKey = '';
    btUncertainKey = '';
    clearErrors();
    renderControls();
  }

  async function chooseTorrentFile() {
    if (locked() || draft || correction) return;
    clearErrors();
    btPreviewBusy = true;
    renderControls();
    try {
      const result = await btChooseTorrent();
      if (disposed) return;
      if (result.cancelled) return;
      if (result.error) showError('form', result.error);
      else if (result.preview) applyBtPreview(result.preview, 'file', '');
    } catch (error) {
      if (!disposed) showError('form', error?.message || '无法打开种子选择器，请重试。');
    } finally {
      btPreviewBusy = false;
      renderControls();
    }
  }

  /** 保留输入框原文，用户勾选时才为预览和后续确认使用同一条扩展链接。 */
  async function previewCurrentMagnet() {
    if (locked()) return;
    const original = fields.source.value.trim();
    const magnet = element('bt-public-trackers').checked ? publicTrackerMagnet(original) : original;
    if (!magnet.toLowerCase().startsWith('magnet:?')) {
      showError('source', '请输入以 magnet:? 开头的有效磁力链接。');
      return;
    }
    // 请求期间锁定输入，避免用户看到的清单与提交时的来源不一致。
    clearErrors();
    btPreviewBusy = true;
    renderControls();
    try {
      const result = await btPreview({ magnet, useFile: false });
      if (disposed) return;
      if (result.error) showError('form', result.error);
      else if (result.preview) applyBtPreview(result.preview, 'magnet', magnet);
    } catch (error) {
      if (!disposed) showError('form', error?.message || '解析磁力链接失败，请重试。');
    } finally {
      btPreviewBusy = false;
      renderControls();
    }
  }

  function renderBtPreviewList(isLocked) {
    const panel = element('bt-preview-panel');
    setProperty(panel, 'hidden', !btPreviewData);
    if (!btPreviewData) return;

    const summary = summarizePreviewSelection(btPreviewData, btSelectedFiles);
    setText(element('bt-preview-name'), btPreviewData.name);
    setProperty(element('bt-tracker-limit'), 'hidden', !btPreviewData.trackersTruncated);
    const hashEl = element('bt-preview-hash');
    setText(hashEl, `InfoHash: ${btPreviewData.infoHash.slice(0, 16)}…`);
    setProperty(hashEl, 'title', btPreviewData.infoHash);
    setText(element('bt-preview-summary'), `已选 ${summary.count} / ${btPreviewData.files.length} 个文件 · ${bytes(summary.total)}`);

    const selectAll = element('bt-select-all');
    setProperty(selectAll, 'checked', summary.allSelected);
    setProperty(selectAll, 'indeterminate', summary.count > 0 && !summary.allSelected);
    setProperty(selectAll, 'disabled', isLocked);
    setProperty(element('bt-clear-source'), 'disabled', isLocked);

    const list = element('bt-file-list');
    list.replaceChildren();
    for (const file of btPreviewData.files) {
      const li = document.createElement('li');
      const label = document.createElement('label');
      label.className = 'bt-file-item';
      const cb = document.createElement('input');
      cb.type = 'checkbox';
      cb.checked = btSelectedFiles.has(file.index);
      cb.disabled = isLocked;
      cb.addEventListener('change', () => {
        if (cb.checked) btSelectedFiles.add(file.index);
        else btSelectedFiles.delete(file.index);
        btSubmissionKey = '';
        renderControls();
      });
      const pathSpan = document.createElement('span');
      pathSpan.className = 'bt-file-path';
      pathSpan.textContent = file.path;
      pathSpan.title = file.path;
      const sizeSpan = document.createElement('span');
      sizeSpan.className = 'bt-file-size';
      sizeSpan.textContent = bytes(file.size);
      label.append(cb, pathSpan, sizeSpan);
      li.append(label);
      list.append(li);
    }
  }

  function renderControls() {
    if (!dialog || disposed) return;
    const state = gate.state();
    const isLocked = locked();
    const mode = currentSourceMode();
    const detected = detectInputSource(fields.source.value);
    const isBtMode = mode === 'file' || mode === 'magnet' || Boolean(btPreviewData);
    const isBatchMode = mode === 'batch';
    const received = draft ? draft.rows().filter(row => row.id).length : 0;
    const remaining = draft ? draft.rows().length - received : 0;

    // 顶部识别标签
    const badge = element('add-mode-badge');
    const badgeLabels = {
      ...Object.fromEntries(Object.entries(cloudNames).map(([id, name]) => [id, `${name}分享`])),
      empty: '自动识别',
      single: correction ? `修正第 ${draft.item(correction).line} 行` : '常规下载',
      batch: `批量下载 · ${draft ? draft.rows().length : detected.lines.length} 条`,
      magnet: '磁力链接 · BT',
      file: '种子文件 · BT',
      'mixed-magnet': '磁力需单独添加',
    };
    setText(badge, badgeLabels[mode] || '自动识别');
    setAttribute(badge, 'data-mode', mode);

    // 来源区与种子文件选择切换
    setProperty(element('unified-source-area'), 'hidden', btSourceKind === 'file');
    setProperty(element('add-choose-torrent'), 'disabled', isLocked || Boolean(draft) || Boolean(correction));
    setProperty(element('add-choose-torrent'), 'hidden', Boolean(draft) || Boolean(correction));

    element('add-cloud').disabled = isLocked || Boolean(draft) || Boolean(correction) || isBtMode;
    fields.source.disabled = isLocked;
    fields.source.readOnly = Boolean(draft && !correction);
    fields.directory.disabled = isLocked;
    fields.filename.disabled = isLocked || isBatchMode || isBtMode;
    fields.connections.disabled = isLocked || isBtMode;
    element('choose-directory').disabled = isLocked;

    // 高级选项仅常规下载展示
    setProperty(element('advanced-options'), 'hidden', isBtMode || Object.hasOwn(cloudNames, mode));
    setProperty(element('single-filename'), 'hidden', isBatchMode || isBtMode);
    for (const chip of form.querySelectorAll('[data-conn-preset]')) {
      chip.disabled = isLocked || isBtMode;
      chip.classList.toggle('active', fields.connections.value.trim() === chip.dataset.connPreset);
    }

    // 无 Tracker 时只提供显式选择，不修改种子文件或自带 Tracker 的磁力。
    const showMagnetParse = mode === 'magnet' && !btPreviewData;
    const canExpand = showMagnetParse && Boolean(publicTrackerMagnet(detected.magnet));
    setProperty(element('bt-public-option'), 'hidden', !canExpand);
    setProperty(element('bt-public-trackers'), 'disabled', isLocked || !canExpand);
    if (!canExpand) element('bt-public-trackers').checked = false;
    setProperty(element('bt-preview-magnet'), 'hidden', !showMagnetParse);
    setProperty(element('bt-preview-magnet'), 'disabled', isLocked);

    setText(
      element('source-label'),
      draft && !correction
        ? '本批次原始链接'
        : correction
          ? `修正第 ${draft.item(correction).line} 行链接`
          : '下载链接 / 磁力链接',
    );
    setText(
      element('source-help'),
      draft && !correction
        ? '原链接已锁定；可调整未接收项的默认保存位置与并发，成功项不会重复创建。'
        : mode === 'magnet' && btPreviewData
          ? '已解析磁力元数据；勾选需要的文件后即可开始下载，修改链接将重新解析。'
          : mode === 'magnet' && !btPreviewData
            ? canExpand ? '链接未附带 Tracker，默认通过 DHT 查找节点。' : '解析磁力链接后即可选择要下载的文件。'
          : mode === 'mixed-magnet'
            ? '磁力链接需要单独解析文件清单，请不要与普通链接混在同一批中。'
            : Object.hasOwn(cloudNames, mode) ? '自动识别分享文本中的提取码，也可以在选文件时补填。'
            : '支持网盘分享、HTTP / HTTPS / FTP / HLS / Magnet，多行普通链接自动批量创建。',
    );

    renderBtPreviewList(isLocked);

    // 按钮文案与可用性
    element('batch-new').hidden = !draft || Boolean(correction);
    element('batch-new').disabled = isLocked;
    setText(element('cancel-add'), isLocked || draft ? '关闭' : '取消');
    element('cancel-add').disabled = btPreviewBusy || btSubmitBusy || directoryPending;

    const btSummary = summarizePreviewSelection(btPreviewData, btSelectedFiles);
    let submitText = '开始下载';
    let submitDisabled = false;

    if (btPreviewBusy) {
      submitText = '正在解析种子…';
      submitDisabled = true;
    } else if (btSubmitBusy) {
      submitText = '正在创建 BT 任务…';
      submitDisabled = true;
    } else if (state.busy) {
      submitText = '正在校验…';
      submitDisabled = true;
    } else if (directoryPending) {
      submitDisabled = true;
    } else if (btUncertainKey || state.uncertain) {
      submitText = '确认上次提交';
    } else if (btActive()) {
      submitText = '开始 BT 下载';
      submitDisabled = !btPreviewData || btSummary.count === 0 || !fields.directory.value.trim();
    } else if (mode === 'magnet') {
      submitText = '解析磁力链接';
    } else if (mode === 'mixed-magnet') {
      submitText = '开始下载';
      submitDisabled = true;
    } else if (draft && !correction) {
      submitText = remaining ? `重试未接收 (${remaining})` : '已全部接收';
      submitDisabled = !remaining;
    } else if (correction) {
      submitText = '提交单项修正';
    } else if (isBatchMode) {
      submitText = `批量添加 (${detected.lines.length})`;
    }

    if (Object.hasOwn(cloudNames, mode) && !isLocked) submitText = '选择分享文件';
    element('submit-add').disabled = submitDisabled;
    setText(element('submit-add'), submitText);

    const statusText = btPreviewBusy
      ? mode === 'magnet' ? '正在查找节点并获取文件清单，最多等待 60 秒…' : '正在读取种子文件…'
      : btSubmitBusy
        ? '正在校验目录并创建 BT 任务…'
        : btUncertainKey
          ? '上次 BT 提交结果未确认，原参数已锁定；再次点击将复用同一提交键，不会重复创建。'
          : state.busy
            ? '正在逐项校验链接，完成后列出结果。关闭窗口不会取消本次提交。'
            : state.uncertain
              ? '提交结果未确认，原输入暂时锁定。再次提交仅用于确认同一请求。'
              : correction
                ? `正在修正原批次第 ${draft.item(correction).line} 行。`
                : '';
    setText(element('submit-status'), statusText);

    setAttribute(form, 'aria-busy', String(state.busy || directoryPending || btPreviewBusy || btSubmitBusy));
    for (const button of element('batch-result-rows').querySelectorAll('button')) button.disabled = isLocked;
  }

  function renderResults() {
    if (!dialog || disposed) return;
    const rows = draft?.rows() || [];
    element('batch-results').hidden = Boolean(correction) || !rows.length;
    const tbody = element('batch-result-rows');
    tbody.replaceChildren();
    const received = rows.filter(row => row.id).length;
    setText(element('batch-summary'), `本批次 ${rows.length} 项：已接收 ${received}，未接收 ${rows.length - received}`);
    for (const row of rows) {
      const tr = document.createElement('tr');
      for (const text of [String(row.line), row.id ? '已接收' : row.error ? '未接收' : '待接收', row.id ? row.filename || '任务已创建' : row.error || '等待校验']) {
        const td = document.createElement('td');
        td.textContent = text;
        tr.append(td);
      }
      const action = document.createElement('button');
      action.type = 'button';
      action.dataset.key = row.key;
      action.dataset.action = row.id ? 'show' : 'correct';
      action.textContent = row.id ? '查看任务' : '单独修正';
      const td = document.createElement('td');
      td.append(action);
      tr.append(td);
      tbody.append(tr);
    }
  }

  function resultAction(event) {
    const button = event.target.closest('button[data-key]');
    if (!button || locked() || !draft) return;
    const row = draft.rows().find(item => item.key === button.dataset.key);
    if (!row) return;
    if (button.dataset.action === 'show' && row.id) {
      accepted(row.id);
      dialog.close();
      refresh();
      return;
    }
    if (row.id) return;
    const item = draft.item(row.key);
    correction = row.key;
    submission = '';
    fields.source.value = item.url;
    fields.filename.value = item.filename || '';
    fields.directory.value = item.directory;
    fields.connections.value = item.connections;
    clearErrors();
    renderResults();
    renderControls();
    fields.source.focus();
  }

  function buildStandardOperation() {
    if (!fields.directory.value.trim()) { showError('directory', '请选择保存位置'); return null; }
    const connections = parseConnections(fields.connections.value);
    if (connections === null) { showError('connections', '请输入 1～32 的整数。'); return null; }

    const mode = currentSourceMode();
    if (mode === 'batch') {
      if (!draft) {
        draft = createBatchDraft({
          text: fields.source.value,
          directory: fields.directory.value.trim(),
          connections,
        });
      } else {
        draft.defaults({ directory: fields.directory.value.trim(), connections });
      }
      const request = draft.request();
      if (!request.items.length) return null;
      return { kind: 'batch', method: 'AddBatch', request };
    }

    const url = fields.source.value.trim();
    if (!url) { showError('source', '请输入下载链接或选择 .torrent 种子文件'); return null; }
    const options = {
      url,
      directory: fields.directory.value.trim(),
      filename: fields.filename.value,
      connections,
    };
    if (correction) {
      return { kind: 'correction', key: correction, method: 'AddBatch', request: draft.correct(correction, options) };
    }
    submission ||= crypto.randomUUID();
    return { kind: 'single', method: 'Add', request: { submission, ...options } };
  }

  async function submitBt() {
    const summary = summarizePreviewSelection(btPreviewData, btSelectedFiles);
    const directory = fields.directory.value.trim();
    if (!btPreviewData || !btSourceKind) {
      showError('form', '请先选择种子文件或解析磁力链接。');
      return;
    }
    if (!summary.count) {
      showError('form', '请至少勾选一个要下载的文件。');
      return;
    }
    if (!directory) {
      showError('directory', '请选择保存位置。');
      return;
    }

    const key = btUncertainKey || btSubmissionKey || crypto.randomUUID();
    btSubmissionKey = key;
    btSubmitBusy = true;
    renderControls();
    try {
      const result = await btAdd({
        key,
        magnet: btSourceKind === 'magnet' ? btPreviewedMagnet : '',
        useFile: btSourceKind === 'file',
        directory,
        selected: summary.selectedIndexes,
      });
      if (disposed) return;
      btUncertainKey = '';
      if (result.error) {
        btSubmissionKey = '';
        showError('form', result.error);
        return;
      }
      saveLastDirectory(directory);
      btPreviewData = null;
      btSourceKind = '';
      btPreviewedMagnet = '';
      btSelectedFiles = new Set();
      btSubmissionKey = '';
      fields.source.value = '';
      if (dialog.open) dialog.close();
      feedback(
        result.started
          ? 'BT 任务已创建并开始下载。'
          : result.notice
            ? `BT 任务已创建但暂未开始：${result.notice}`
            : 'BT 任务已创建，可在列表中继续启动。',
        Boolean(!result.started && result.notice),
      );
      btAccepted?.(result.id);
    } catch (error) {
      if (disposed) return;
      btUncertainKey = key;
      showError('form', error?.message || '未能确认提交结果，请再次点击“确认上次提交”。');
    } finally {
      btSubmitBusy = false;
      renderControls();
    }
  }

  function handleStandardReply(submitted, response) {
    if (submitted.kind === 'single') {
      if (response.error) { submission = ''; showError(response.field, response.error); return; }
      saveLastDirectory(fields.directory.value);
      if (dialog.open) { accepted(response.id); dialog.close(); }
      submission = '';
      fields.source.value = '';
      fields.filename.value = '';
      fields.connections.value = '8';
      feedback('下载任务已创建。', false);
      return;
    }
    if (response.error) { showError(response.field, response.error); return; }
    saveLastDirectory(fields.directory.value);
    draft.apply(response);
    if (submitted.kind === 'correction') {
      const item = response.items[0];
      if (!item.id) { showError(item.field, item.error); return; }
      correction = null;
      fields.source.value = draft.rows().map(r => draft.item(r.key).url).join('\n');
      fields.directory.value = draft.directory;
      fields.connections.value = draft.connections;
    }
    renderResults();
    const rows = draft.rows();
    const count = rows.filter(row => row.id).length;
    feedback(`本批次已接收 ${count}/${rows.length} 项${count === rows.length ? '' : '；可重新打开新建下载处理未接收项'}。`, count !== rows.length);
    if (dialog.open) element('batch-summary').focus();
  }

  function browseCloud(text) {
    if (locked() || isClosing()) return;
    if (!fields.directory.value.trim()) return showError('directory', '请先选择保存目录');
    openDrive({ text, provider: text ? detectInputSource(text).kind : undefined, directory: fields.directory.value.trim(), done: id => {
      saveLastDirectory(fields.directory.value.trim());
      fields.source.value = '';
      submission = '';
      dialog.close();
      accepted(id);
      refresh();
    } });
  }

  async function submit(event) {
    event.preventDefault();
    if (gate.state().busy || directoryPending || btPreviewBusy || btSubmitBusy || isClosing() || disposed) return;
    clearErrors();

    const mode = currentSourceMode();
    if (Object.hasOwn(cloudNames, mode)) return browseCloud(fields.source.value);
    // 磁力链接尚未解析时，直接提交自动触发元数据解析
    if (mode === 'magnet' && !btPreviewData && !btUncertainKey) {
      await previewCurrentMagnet();
      return;
    }
    if (mode === 'mixed-magnet') {
      showError('source', '磁力链接需要单独解析文件清单，请勿与普通链接混排批量提交。');
      return;
    }
    if (btActive()) {
      await submitBt();
      return;
    }

    let submitted;
    try {
      submitted = gate.state().uncertain ? undefined : buildStandardOperation();
    } catch (error) {
      showError('source', error.message);
      return;
    }
    if (!submitted && !gate.state().uncertain) return;
    renderResults();
    const outcome = await gate.send(submitted);
    if (disposed || !outcome) return;
    if (outcome.unknown) {
      showError('form', '未能确认提交结果。请再次提交确认原请求，不会重复创建已接收任务。');
    } else {
      handleStandardReply(outcome.operation, outcome.response);
    }
    renderControls();
    refresh();
  }

  async function chooseDirectory() {
    if (locked()) return;
    directoryPending = true;
    renderControls();
    try {
      const directory = await selectDirectory({ current: fields.directory.value });
      if (directory) {
        fields.directory.value = directory;
        saveLastDirectory(directory);
        submission = '';
        btSubmissionKey = '';
      }
    } catch {
      showError('directory', '目录选择器未能打开，请重新选择或输入完整路径');
    } finally {
      directoryPending = false;
      renderControls();
    }
  }

  element('add').addEventListener('click', () => open());
  element('empty-add').addEventListener('click', () => open());
  element('empty-torrent')?.addEventListener('click', () => open({ chooseTorrent: true }));
  window.addEventListener('pagehide', () => { disposed = true; }, { once: true });

  return Object.freeze({ open });
}
