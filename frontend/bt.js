import { bytes } from './format.js';
import { setText, setProperty } from './dom-text.js';
import { btDeleteMessage, createBtPoller } from './bt-model.js';

// installBtController 管理 BT 任务数据轮询、控制命令及 Tracker／文件回执／删除弹窗；
// 列表渲染统一交由主列表视图，不再在底部独立分屏。
export function installBtController({
  btList,
  btControl,
  btReceipt,
  btTrackers,
  onBtChanged,
  isClosing,
  onChange,
  feedback,
}) {
  let receiptRow = null;
  let receiptStart = 0;
  let receiptRequest = 0;
  let rows = [];
  let disposed = false;
  const pendingControls = new Set();
  let deleteTarget = null;
  let deleteBusy = false;
  let trackerTarget = null;

  const element = id => document.getElementById(id);
  const trackerDialog = element('bt-trackers');
  const trackerInput = element('bt-trackers-add');
  const trackerSave = element('bt-trackers-save');
  const trackerList = element('bt-trackers-list');
  const trackerStatus = element('bt-trackers-status');

  function notify(message, error = false) {
    feedback?.(message, error);
  }

  const poller = createBtPoller({
    read: btList,
    render: nextRows => {
      rows = nextRows;
      const modal = element('bt-receipt');
      if (receiptRow && modal?.open && !rows.some(row => row.id === receiptRow.id && row.generation === receiptRow.generation && row.state === 'completed')) {
        modal.close();
      }
      if (trackerTarget && trackerDialog?.open && !rows.some(row => row.id === trackerTarget.id && row.generation === trackerTarget.generation && (row.state === 'paused' || row.state === 'failed'))) {
        trackerDialog.close();
      }
      onChange?.(rows);
    },
    onError: error => {
      notify(error?.message || '暂时无法读取 BT 任务列表，请稍后重试。', true);
    },
    isHidden: () => document.hidden,
  });

  async function showReceipt(row, start = 0) {
    const modal = element('bt-receipt');
    if (!modal) return;
    if (!modal.open) modal.showModal();
    receiptRow = row;
    receiptStart = start;
    const request = ++receiptRequest;
    setText(element('bt-receipt-title'), `${row.name} · 文件回执`);
    const status = element('bt-receipt-status');
    const list = element('bt-receipt-list');
    list.replaceChildren();
    setText(status, '正在读取文件清单…');
    element('bt-receipt-prev').disabled = start === 0;
    element('bt-receipt-next').disabled = start + 100 >= row.files;
    try {
      const { files } = await btReceipt({ id: row.id, generation: row.generation, start });
      if (disposed || !modal.open || request !== receiptRequest) return;
      if (files.length !== Math.min(100, row.files - start) || files[0]?.index !== start) throw new Error();
      list.start = start + 1;
      for (const file of files) {
        const item = document.createElement('li');
        item.textContent = `${file.path} · ${bytes(file.size)} · ${file.selected ? '已完成' : '已跳过'}`;
        list.append(item);
      }
      setText(status, `第 ${start + 1}–${start + files.length} 项，共 ${row.files} 项`);
    } catch {
      if (!disposed && modal.open && request === receiptRequest) setText(status, '文件回执已不可用。');
    }
  }

  element('bt-receipt-close')?.addEventListener('click', () => element('bt-receipt').close());
  element('bt-receipt-x')?.addEventListener('click', () => element('bt-receipt').close());
  element('bt-receipt')?.addEventListener('close', () => {
    if (!element('bt-receipt').open) { receiptRow = null; receiptRequest++; }
  });
  element('bt-receipt-prev')?.addEventListener('click', () => { if (receiptRow) showReceipt(receiptRow, Math.max(0, receiptStart - 100)); });
  element('bt-receipt-next')?.addEventListener('click', () => { if (receiptRow) showReceipt(receiptRow, receiptStart + 100); });

  async function openTrackers(row) {
    if (!trackerDialog || disposed || isClosing()) return;
    trackerTarget = row;
    trackerInput.value = '';
    trackerList.replaceChildren();
    setText(trackerStatus, '正在读取 Tracker 列表…');
    trackerSave.disabled = true;
    trackerDialog.showModal();
    try {
      const { labels, error } = await btTrackers({ id: row.id, generation: row.generation });
      if (disposed || !trackerDialog.open || trackerTarget !== row) return;
      setText(trackerStatus, error || (labels.length ? '' : '当前任务暂无已登记的 Tracker，可在下方新增。'));
      if (error) return;
      for (const [index, label] of labels.entries()) {
        const box = document.createElement('input');
        box.type = 'checkbox';
        box.checked = true;
        box.value = String(index);
        const item = document.createElement('label');
        item.append(box, document.createTextNode(label));
        trackerList.append(item);
      }
      trackerSave.disabled = false;
    } catch {
      if (trackerTarget === row) setText(trackerStatus, '读取失败，请重新打开。');
    }
  }

  trackerSave?.addEventListener('click', async () => {
    const row = trackerTarget;
    if (!row || trackerSave.disabled) return;
    const keep = [...trackerList.querySelectorAll('input:checked')].map(box => Number(box.value));
    const add = trackerInput.value.split(/\r?\n/).map(value => value.trim()).filter(Boolean);
    trackerSave.disabled = true;
    try {
      const { error } = await btTrackers({ id: row.id, generation: row.generation, edit: { keep, add } });
      if (disposed || !trackerDialog.open || trackerTarget !== row) return;
      if (error) { setText(trackerStatus, error); trackerSave.disabled = false; return; }
      // 仅在保存确认成功后清空输入框，校验失败时保留用户输入以便修改重提。
      trackerInput.value = '';
      trackerDialog.close();
      notify('Tracker 已保存，下次启动任务时生效。', false);
      poller.refresh();
    } catch {
      if (trackerTarget === row) {
        setText(trackerStatus, '保存结果未确认，请关闭后重新查看。');
        trackerSave.disabled = false;
      }
    }
  });
  trackerDialog?.addEventListener('close', () => {
    if (!trackerDialog.open) { trackerTarget = null; trackerInput.value = ''; }
  });
  element('bt-trackers-close')?.addEventListener('click', () => trackerDialog.close());
  element('bt-trackers-x')?.addEventListener('click', () => trackerDialog.close());

  async function runControl(row, action) {
    if (disposed || pendingControls.has(row.id) || isClosing()) return;
    pendingControls.add(row.id);
    onChange?.(rows);
    try {
      const result = await btControl({ id: row.id, action });
      if (disposed) return;
      if (result.error) {
        notify(result.error, true);
      } else {
        const labels = {
          start: 'BT 任务已开始下载。',
          pause: 'BT 任务已暂停。',
          seed: '已开启完成后做种。',
          unseed: '已关闭完成后做种。',
          delete: btDeleteMessage(result.kept),
        };
        notify(labels[action] || '操作已完成。', false);
      }
    } catch (error) {
      if (!disposed) notify(error?.message || '未能确认 BT 操作结果，请核对列表状态后重试。', true);
    } finally {
      pendingControls.delete(row.id);
      onChange?.(rows);
      poller.refresh();
    }
  }

  function openDeleteDialog(row) {
    if (disposed || isClosing() || pendingControls.has(row.id)) return;
    const dlg = element('bt-remove-dialog');
    deleteTarget = row;
    setText(element('bt-remove-summary'), `删除 BT 任务“${row.name}”？`);
    setText(
      element('bt-remove-consequence'),
      '将结束该任务的播放、停止下载并清理应用登记的子目录文件；子目录内其他未登记文件会被保留，目录外文件不受影响。',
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

  element('bt-remove-cancel')?.addEventListener('click', () => {
    if (!deleteBusy) { deleteTarget = null; element('bt-remove-dialog').close(); }
  });
  element('bt-remove-confirm')?.addEventListener('click', confirmDelete);

  const subscription = onBtChanged(
    () => poller.refresh(),
    () => notify('BT 事件订阅异常，可手动操作以同步状态。', true),
  );
  const visibilityHandler = () => poller.onVisibilityChange();
  document.addEventListener('visibilitychange', visibilityHandler);

  return Object.freeze({
    getRows: () => rows,
    isPending: id => pendingControls.has(id),
    runControl,
    openDeleteDialog,
    openTrackers,
    showReceipt,
    refresh: () => poller.refresh(),
    dispose: () => {
      if (disposed) return;
      disposed = true;
      poller.dispose();
      subscription.dispose();
      document.removeEventListener('visibilitychange', visibilityHandler);
    },
  });
}
