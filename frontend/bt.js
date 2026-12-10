import { bytes } from './format.js';
import { setText, setProperty, setAttribute } from './dom-text.js';
import {
  btStateLabel,
  btPercent,
  summarizePreviewSelection,
  btDeleteMessage,
  createBtPoller,
} from './bt-model.js';

// installBtPanel 独立管理 BT 任务列表与新增对话框，不并入常规任务列表以保持各自契约边界。
export function installBtPanel({
  btChooseTorrent,
  btPreview,
  btAdd,
  btList,
  btControl,
  btReceipt,
  btTrackers,
  onBtChanged,
  chooseDirectory: selectDirectory,
  defaultDirectory,
  isClosing,
}) {
  const section = document.querySelector('#bt-section');
  const tbody = document.querySelector('#bt-tasks');
  const empty = document.querySelector('#bt-empty');
  const countLabel = document.querySelector('#bt-count');
  const feedback = document.querySelector('#bt-feedback');
  const openButtons = [document.querySelector('#bt-add-open'), document.querySelector('#toolbar-bt-add')].filter(Boolean);

  let receiptRow;
  let receiptStart = 0;
  let receiptRequest = 0;
  let rows = [];
  let disposed = false;
  const pendingControls = new Set();
  let deleteTarget = null;
  let deleteBusy = false;

  // 新增对话框状态：保持懒创建，预览后允许勾选文件，未知提交保留原 key 避免重复登记。
  let dialog;
  let form;
  let preview = null;
  let sourceKind = ''; // 'magnet' | 'file' | ''
  let previewedMagnet = '';
  let selectedFiles = new Set();
  let previewBusy = false;
  let submitBusy = false;
  let directoryBusy = false;
  let submissionKey = '';
  let uncertainKey = '';

  const element = id => document.getElementById(id);

  function showFeedback(message, error = false) {
    setText(feedback, message);
    feedback.classList.toggle('success', !error);
  }

  const poller = createBtPoller({
    read: btList,
    render: nextRows => {
      rows = nextRows;
      if (receiptRow && !rows.some(row => row.id === receiptRow.id && row.generation === receiptRow.generation && row.state === 'completed')) element('bt-receipt').close();
      renderList();
    },
    onError: error => {
      showFeedback(error?.message || '暂时无法读取 BT 任务列表，请稍后重试。', true);
    },
    isHidden: () => document.hidden,
  });

  async function showReceipt(row, start) {
    const modal = element('bt-receipt');
    if (!modal.open) modal.showModal();
    receiptRow = row;
    receiptStart = start;
    const request = ++receiptRequest;
    element('bt-receipt-title').textContent = `${row.name} · 文件回执`;
    const status = element('bt-receipt-status');
    const list = element('bt-receipt-list');
    list.replaceChildren();
    status.textContent = '正在读取…';
    element('bt-receipt-prev').disabled = start === 0;
    element('bt-receipt-next').disabled = start + 100 >= row.files;
    try {
      const { files } = await btReceipt({ id: row.id, generation: row.generation, start });
      if (disposed || !modal.open || request !== receiptRequest) return;
      if (files.length !== Math.min(100, row.files - start) || files[0]?.index !== start) throw new Error();
      list.start = start + 1;
      for (const file of files) {
        const item = document.createElement('li');
        item.textContent = `${file.path} · ${file.size} B · ${file.selected ? '已完成' : '已跳过'}`;
        list.append(item);
      }
      status.textContent = `第 ${start + 1}–${start + files.length} 项，共 ${row.files} 项`;
    } catch {
      if (!disposed && modal.open && request === receiptRequest) status.textContent = '文件回执已不可用。';
    }
  }
  element('bt-receipt-close').onclick = () => element('bt-receipt').close();
  element('bt-receipt').onclose = () => { if (!element('bt-receipt').open) { receiptRow = null; receiptRequest++; } };
  element('bt-receipt-prev').onclick = () => showReceipt(receiptRow, receiptStart - 100);
  element('bt-receipt-next').onclick = () => showReceipt(receiptRow, receiptStart + 100);

  const trackerDialog = element('bt-trackers');
  const trackerInput = element('bt-trackers-add');
  const trackerSave = element('bt-trackers-save');
  const trackerList = element('bt-trackers-list');
  const trackerStatus = element('bt-trackers-status');
  let trackerTarget = null;
  async function openTrackers(row) {
    trackerTarget = row;
    trackerInput.value = '';
    trackerList.replaceChildren();
    trackerStatus.textContent = '正在读取…';
    trackerSave.disabled = true;
    trackerDialog.showModal();
    try {
      const { labels, error } = await btTrackers({ id: row.id, generation: row.generation });
      if (disposed || !trackerDialog.open || trackerTarget !== row) return;
      trackerStatus.textContent = error;
      if (error) return;
      for (const [index, label] of labels.entries()) {
        const box = document.createElement('input');
        box.type = 'checkbox'; box.checked = true; box.value = String(index);
        const item = document.createElement('label');
        item.append(box, document.createTextNode(label));
        trackerList.append(item);
      }
      trackerSave.disabled = false;
    } catch { if (trackerTarget === row) trackerStatus.textContent = '读取失败，请重新打开。'; }
  }
  trackerSave.onclick = async () => {
    const row = trackerTarget;
    if (!row || trackerSave.disabled) return;
    const keep = [...trackerList.querySelectorAll('input:checked')].map(box => Number(box.value));
    const add = trackerInput.value.split(/\r?\n/).map(value => value.trim()).filter(Boolean);
    trackerSave.disabled = true;
    trackerInput.value = '';
    try {
      const { error } = await btTrackers({ id: row.id, generation: row.generation, edit: { keep, add } });
      if (disposed || !trackerDialog.open || trackerTarget !== row) return;
      if (error) { trackerStatus.textContent = error; trackerSave.disabled = false; return; }
      trackerDialog.close();
      showFeedback('Tracker 已保存，下次启动任务时生效。');
      poller.refresh();
    } catch { if (trackerTarget === row) trackerStatus.textContent = '保存结果未确认，请关闭后重新查看。'; }
  };
  trackerDialog.onclose = () => { if (!trackerDialog.open) { trackerTarget = null; trackerInput.value = ''; } };
  element('bt-trackers-close').onclick = () => trackerDialog.close();

  const subscription = onBtChanged(
    () => poller.refresh(),
    () => showFeedback('BT 事件订阅异常，可手动重新操作以同步状态。', true),
  );

  // renderList 渲染 BT 任务表与行内操作按钮，所有名称与错误按纯文本输出。
  function renderList() {
    if (disposed) return;
    const closing = isClosing();
    for (const button of openButtons) setProperty(button, 'disabled', closing);
    setText(countLabel, `${rows.length} 个任务`);
    setProperty(empty, 'hidden', rows.length > 0);
    setProperty(section.querySelector('.bt-table-wrap'), 'hidden', rows.length === 0);

    tbody.replaceChildren();
    for (const row of rows) {
      const tr = document.createElement('tr');
      const busy = pendingControls.has(row.id) || closing || row.state === 'removing';

      const nameCell = document.createElement('td');
      nameCell.className = 'bt-name-cell';
      nameCell.textContent = row.name;
      nameCell.title = `${row.name}（${row.infoHash}）`;

      const stateCell = document.createElement('td');
      stateCell.textContent = btStateLabel(row);
      if (row.error) stateCell.title = row.error;

      const filesCell = document.createElement('td');
      filesCell.textContent = `${row.selectedFiles} / ${row.files}`;

      const sizeCell = document.createElement('td');
      sizeCell.textContent = `${bytes(row.saved)} / ${bytes(row.total)}`;

      const progressCell = document.createElement('td');
      progressCell.textContent = `${btPercent(row).toFixed(1)}%`;

      const seedCell = document.createElement('td');
      const seedLabel = document.createElement('label');
      seedLabel.className = 'bt-seed-toggle';
      const seedBox = document.createElement('input');
      seedBox.type = 'checkbox';
      seedBox.checked = row.seed;
      seedBox.disabled = busy;
      seedBox.setAttribute('aria-label', `完成后做种：${row.name}`);
      seedBox.addEventListener('change', () => runControl(row, seedBox.checked ? 'seed' : 'unseed'));
      const seedText = document.createElement('span');
      seedText.textContent = row.seed ? '开启' : '关闭';
      seedLabel.append(seedBox, seedText);
      seedCell.append(seedLabel);

      const actionCell = document.createElement('td');
      actionCell.className = 'bt-actions-cell';
      if (row.state === 'downloading') {
        const pauseBtn = document.createElement('button');
        pauseBtn.type = 'button';
        pauseBtn.textContent = '暂停';
        pauseBtn.disabled = busy;
        pauseBtn.addEventListener('click', () => runControl(row, 'pause'));
        actionCell.append(pauseBtn);
      } else if (row.state === 'paused' || row.state === 'failed') {
        const startBtn = document.createElement('button');
        startBtn.type = 'button';
        startBtn.textContent = row.state === 'failed' ? '重试' : '继续';
        startBtn.disabled = busy;
        startBtn.addEventListener('click', () => runControl(row, 'start'));
        actionCell.append(startBtn);
      }
      if (row.state === 'paused') {
        const edit = document.createElement('button');
        edit.textContent = 'Tracker 管理'; edit.disabled = busy;
        edit.onclick = () => openTrackers(row);
        actionCell.append(edit);
      }
      if (row.state === 'completed') {
        const receipt = document.createElement('button');
        receipt.textContent = '文件回执';
        receipt.disabled = busy;
        receipt.onclick = () => showReceipt(row, 0);
        actionCell.append(receipt);
      }
      const deleteBtn = document.createElement('button');
      deleteBtn.type = 'button';
      deleteBtn.textContent = row.state === 'removing' ? '重试删除' : '删除';
      deleteBtn.disabled = pendingControls.has(row.id) || closing;
      deleteBtn.addEventListener('click', () => openDeleteDialog(row));
      actionCell.append(deleteBtn);

      tr.append(nameCell, stateCell, filesCell, sizeCell, progressCell, seedCell, actionCell);
      tbody.append(tr);
    }
  }

  // runControl 对同一 BT 任务互斥提交控制命令，并等待后端真实回执后刷新。
  async function runControl(row, action) {
    if (disposed || pendingControls.has(row.id) || isClosing()) return;
    pendingControls.add(row.id);
    renderList();
    try {
      const result = await btControl({ id: row.id, action });
      if (disposed) return;
      if (result.error) {
        showFeedback(result.error, true);
      } else {
        const labels = {
          start: 'BT 任务已开始下载。',
          pause: 'BT 任务已暂停。',
          seed: '已开启完成后做种。',
          unseed: '已关闭完成后做种。',
          delete: btDeleteMessage(result.kept),
        };
        showFeedback(labels[action] || '操作已完成。', false);
      }
    } catch (error) {
      if (!disposed) showFeedback(error?.message || '未能确认 BT 操作结果，请核对列表状态后重试。', true);
    } finally {
      pendingControls.delete(row.id);
      renderList();
      poller.refresh();
    }
  }

  // 删除确认对话框复用固定模板，明确说明仅清理登记文件、未登记文件保留。
  function openDeleteDialog(row) {
    if (disposed || isClosing() || pendingControls.has(row.id)) return;
    const dlg = element('bt-remove-dialog');
    deleteTarget = row;
    setText(element('bt-remove-summary'), `删除 BT 任务“${row.name}”？`);
    setText(
      element('bt-remove-consequence'),
      '将停止该任务并清理应用登记的子目录文件；子目录内其他未登记文件会被保留，目录外文件不受影响。',
    );
    setProperty(element('bt-remove-confirm'), 'disabled', false);
    setProperty(element('bt-remove-cancel'), 'disabled', false);
    dlg.showModal();
    element('bt-remove-cancel').focus();
  }

  async function confirmDelete() {
    if (!deleteTarget || deleteBusy || disposed) return;
    const target = deleteTarget;
    deleteBusy = true;
    setProperty(element('bt-remove-confirm'), 'disabled', true);
    setProperty(element('bt-remove-cancel'), 'disabled', true);
    try {
      await runControl(target, 'delete');
    } finally {
      deleteBusy = false;
      deleteTarget = null;
      const dlg = element('bt-remove-dialog');
      if (dlg.open) dlg.close();
    }
  }

  function dialogLocked() {
    return previewBusy || submitBusy || directoryBusy || Boolean(uncertainKey);
  }

  function clearDialogError() {
    setText(element('bt-error'), '');
  }

  function showDialogError(message) {
    setText(element('bt-error'), message);
  }

  function applyPreview(nextPreview, kind, magnetText) {
    preview = nextPreview;
    sourceKind = kind;
    previewedMagnet = kind === 'magnet' ? magnetText : '';
    selectedFiles = new Set(nextPreview.files.map(file => file.index));
    submissionKey = '';
    uncertainKey = '';
    clearDialogError();
    renderDialog();
  }

  function renderDialog() {
    if (!dialog || disposed) return;
    const locked = dialogLocked();
    const busy = previewBusy || submitBusy || directoryBusy;
    const magnetInput = element('bt-magnet');
    const dirInput = element('bt-directory');
    const summary = summarizePreviewSelection(preview, selectedFiles);

    setProperty(magnetInput, 'disabled', locked);
    setProperty(element('bt-preview-magnet'), 'disabled', locked);
    setProperty(element('bt-choose-torrent'), 'disabled', locked);
    setProperty(dirInput, 'disabled', locked);
    setProperty(element('bt-choose-directory'), 'disabled', locked);
    setProperty(element('bt-cancel'), 'disabled', busy);

    const previewPanel = element('bt-preview-panel');
    setProperty(previewPanel, 'hidden', !preview);
    if (preview) {
      setText(element('bt-preview-name'), preview.name);
      const hashEl = element('bt-preview-hash');
      setText(hashEl, preview.infoHash.slice(0, 16) + '…');
      setProperty(hashEl, 'title', preview.infoHash);
      setText(
        element('bt-preview-summary'),
        `已选 ${summary.count} / ${preview.files.length} 个文件，共 ${bytes(summary.total)}`,
      );
      const selectAll = element('bt-select-all');
      setProperty(selectAll, 'checked', summary.allSelected);
      setProperty(selectAll, 'indeterminate', summary.count > 0 && !summary.allSelected);
      setProperty(selectAll, 'disabled', locked);

      const list = element('bt-file-list');
      list.replaceChildren();
      for (const file of preview.files) {
        const li = document.createElement('li');
        const label = document.createElement('label');
        label.className = 'bt-file-item';
        const cb = document.createElement('input');
        cb.type = 'checkbox';
        cb.checked = selectedFiles.has(file.index);
        cb.disabled = locked;
        cb.addEventListener('change', () => {
          if (cb.checked) selectedFiles.add(file.index);
          else selectedFiles.delete(file.index);
          submissionKey = '';
          renderDialog();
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

    const canSubmit = !busy && Boolean(preview) && summary.count > 0 && Boolean(dirInput.value.trim());
    setProperty(element('bt-submit'), 'disabled', !canSubmit && !uncertainKey);
    setText(
      element('bt-submit'),
      submitBusy ? '正在登记…' : uncertainKey ? '确认上次提交' : '开始 BT 下载',
    );
    setText(
      element('bt-status'),
      previewBusy
        ? '正在解析种子或获取磁力元数据（磁力链接最长等待 60 秒）…'
        : submitBusy
          ? '正在校验目录并创建 BT 任务…'
          : uncertainKey
            ? '上次提交结果未确认，原参数已锁定；再次提交将复用同一提交键，不会重复创建。'
            : sourceKind === 'file'
              ? '当前来源：本地 .torrent 文件（已由后端暂存）。'
              : sourceKind === 'magnet'
                ? '当前来源：磁力链接。'
                : '请选择 .torrent 文件或输入磁力链接后点击解析。',
    );
    setAttribute(form, 'aria-busy', String(busy));
  }

  function ensureDialog() {
    if (dialog) return;
    document.body.append(element('bt-template').content.cloneNode(true));
    dialog = element('bt-dialog');
    form = element('bt-form');

    element('bt-cancel').addEventListener('click', () => {
      if (!previewBusy && !submitBusy && !directoryBusy) dialog.close();
    });

    element('bt-magnet').addEventListener('input', () => {
      if (dialogLocked()) return;
      if (sourceKind === 'magnet' && element('bt-magnet').value.trim() !== previewedMagnet) {
        preview = null;
        sourceKind = '';
        selectedFiles = new Set();
        submissionKey = '';
      }
      renderDialog();
    });

    element('bt-directory').addEventListener('input', () => {
      if (!dialogLocked()) {
        submissionKey = '';
        renderDialog();
      }
    });

    element('bt-select-all').addEventListener('change', event => {
      if (!preview || dialogLocked()) return;
      selectedFiles = event.target.checked ? new Set(preview.files.map(file => file.index)) : new Set();
      submissionKey = '';
      renderDialog();
    });

    element('bt-choose-torrent').addEventListener('click', async () => {
      if (dialogLocked()) return;
      clearDialogError();
      previewBusy = true;
      renderDialog();
      try {
        const result = await btChooseTorrent();
        if (disposed) return;
        if (result.cancelled) return;
        if (result.error) showDialogError(result.error);
        else if (result.preview) applyPreview(result.preview, 'file', '');
      } catch (error) {
        if (!disposed) showDialogError(error?.message || '无法打开种子选择器，请重试。');
      } finally {
        previewBusy = false;
        renderDialog();
      }
    });

    element('bt-preview-magnet').addEventListener('click', async () => {
      if (dialogLocked()) return;
      const magnet = element('bt-magnet').value.trim();
      if (!magnet.toLowerCase().startsWith('magnet:?')) {
        showDialogError('请输入以 magnet:? 开头的有效磁力链接。');
        element('bt-magnet').focus();
        return;
      }
      clearDialogError();
      previewBusy = true;
      renderDialog();
      try {
        const result = await btPreview({ magnet, useFile: false });
        if (disposed) return;
        if (result.error) showDialogError(result.error);
        else if (result.preview) applyPreview(result.preview, 'magnet', magnet);
      } catch (error) {
        if (!disposed) showDialogError(error?.message || '解析磁力链接失败，请重试。');
      } finally {
        previewBusy = false;
        renderDialog();
      }
    });

    element('bt-choose-directory').addEventListener('click', async () => {
      if (dialogLocked()) return;
      clearDialogError();
      directoryBusy = true;
      renderDialog();
      try {
        const directory = await selectDirectory({ current: element('bt-directory').value });
        if (disposed) return;
        if (directory) {
          element('bt-directory').value = directory;
          submissionKey = '';
        }
      } catch {
        if (!disposed) showDialogError('目录选择器未能打开，请重新选择或输入完整路径。');
      } finally {
        directoryBusy = false;
        renderDialog();
      }
    });

    form.addEventListener('submit', async event => {
      event.preventDefault();
      if (previewBusy || submitBusy || directoryBusy || isClosing() || disposed) return;
      clearDialogError();
      const summary = summarizePreviewSelection(preview, selectedFiles);
      const directory = element('bt-directory').value.trim();
      if (!preview || !sourceKind) {
        showDialogError('请先选择种子文件或解析磁力链接。');
        return;
      }
      if (!summary.count) {
        showDialogError('请至少勾选一个要下载的文件。');
        return;
      }
      if (!directory) {
        showDialogError('请选择保存目录。');
        element('bt-directory').focus();
        return;
      }
      const key = uncertainKey || submissionKey || crypto.randomUUID();
      submissionKey = key;
      submitBusy = true;
      renderDialog();
      try {
        const result = await btAdd({
          key,
          magnet: sourceKind === 'magnet' ? previewedMagnet : '',
          useFile: sourceKind === 'file',
          directory,
          selected: summary.selectedIndexes,
        });
        if (disposed) return;
        uncertainKey = '';
        if (result.error) {
          submissionKey = '';
          showDialogError(result.error);
          return;
        }
        // 登记成功后重置本次表单状态；即使启动失败也保留在列表中由用户继续。
        preview = null;
        sourceKind = '';
        previewedMagnet = '';
        selectedFiles = new Set();
        submissionKey = '';
        element('bt-magnet').value = '';
        if (dialog.open) dialog.close();
        showFeedback(
          result.started ? 'BT 任务已创建并开始下载。' : 'BT 任务已创建，请在列表中点击继续开始下载。',
          false,
        );
        poller.refresh();
      } catch (error) {
        if (disposed) return;
        uncertainKey = key;
        showDialogError(error?.message || '未能确认提交结果，请再次点击确认上次提交。');
      } finally {
        submitBusy = false;
        renderDialog();
      }
    });

    dialog.addEventListener('close', () => {
      if (dialog.open) return;
      openButtons[0]?.focus();
    });
  }

  function openAddDialog() {
    if (isClosing() || disposed) return;
    ensureDialog();
    const dirInput = element('bt-directory');
    if (!dirInput.value) dirInput.value = defaultDirectory() || '';
    renderDialog();
    dialog.showModal();
    (dialogLocked() ? element('bt-cancel') : element('bt-magnet')).focus();
  }

  for (const button of openButtons) button.addEventListener('click', openAddDialog);
  element('bt-remove-cancel').addEventListener('click', () => {
    if (!deleteBusy) {
      deleteTarget = null;
      element('bt-remove-dialog').close();
    }
  });
  element('bt-remove-confirm').addEventListener('click', confirmDelete);
  const visibilityHandler = () => poller.onVisibilityChange();
  document.addEventListener('visibilitychange', visibilityHandler);

  renderList();

  return Object.freeze({
    refresh: () => poller.refresh(),
    sync: () => renderList(),
    dispose: () => {
      if (disposed) return;
      disposed = true;
      poller.dispose();
      subscription.dispose();
      document.removeEventListener('visibilitychange', visibilityHandler);
    },
  });
}
