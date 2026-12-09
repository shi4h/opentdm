// BT 任务状态与预览选择的纯逻辑模块，供页面与 Node 单元测试共用。
export const btStateNames = Object.freeze({
  paused: '已暂停',
  downloading: '下载中',
  completed: '已完成',
  failed: '失败',
  removing: '删除中',
});

/** 返回 BT 任务状态的展示文案，未知值回退原始状态避免静默隐藏。 */
export function btStateLabel(row) {
  return btStateNames[row?.state] || row?.state || '未知';
}

/** 计算 BT 已保存进度百分比；零字节任务仅在已完成时显示 100%。 */
export function btPercent(row) {
  if (!row) return 0;
  if (row.total > 0) return Math.min(100, (row.saved / row.total) * 100);
  return row.state === 'completed' ? 100 : 0;
}

/** 只有下载中或删除中需要持续刷新进度，空闲任务停止轮询以节省资源。 */
export function hasActiveBtTasks(rows) {
  return Array.isArray(rows) && rows.some(row => row.state === 'downloading' || row.state === 'removing');
}

/** 汇总当前预览清单中勾选的文件序号、数量与总字节数。 */
export function summarizePreviewSelection(preview, selectedSet) {
  if (!preview || !Array.isArray(preview.files)) {
    return { count: 0, total: 0, allSelected: false, selectedIndexes: [] };
  }
  const selectedIndexes = [];
  let total = 0;
  for (const file of preview.files) {
    if (selectedSet.has(file.index)) {
      selectedIndexes.push(file.index);
      total += file.size;
    }
  }
  selectedIndexes.sort((a, b) => a - b);
  return {
    count: selectedIndexes.length,
    total,
    allSelected: preview.files.length > 0 && selectedIndexes.length === preview.files.length,
    selectedIndexes,
  };
}

/** 根据后端返回的未知文件保留数生成明确的删除反馈文案。 */
export function btDeleteMessage(kept) {
  return kept > 0
    ? `BT 任务已删除；子目录中保留了 ${kept} 个未登记文件。`
    : 'BT 任务已删除。';
}

/** 管理 BT 列表的防重入拉取与按需轮询：活动任务定期同步，空闲或隐藏时停表。 */
export function createBtPoller({
  read,
  render,
  onError = () => {},
  isHidden = () => false,
  intervalMs = 1000,
  schedule = (fn, delay) => setTimeout(fn, delay),
  cancel = id => clearTimeout(id),
}) {
  let active = false;
  let queued = false;
  let disposed = false;
  let timer = null;
  let keepPolling = false;

  function clearTimer() {
    if (timer !== null) {
      cancel(timer);
      timer = null;
    }
  }

  function scheduleNext() {
    clearTimer();
    if (disposed || !keepPolling || isHidden()) return;
    timer = schedule(() => {
      timer = null;
      refresh();
    }, intervalMs);
  }

  async function refresh() {
    if (disposed) return;
    if (active) {
      queued = true;
      return;
    }
    active = true;
    clearTimer();
    try {
      const result = await read();
      if (disposed) return;
      const rows = result.rows;
      keepPolling = hasActiveBtTasks(rows);
      render(rows);
    } catch (error) {
      if (!disposed) onError(error);
    } finally {
      active = false;
      if (!disposed) {
        if (queued) {
          queued = false;
          refresh();
        } else {
          scheduleNext();
        }
      }
    }
  }

  function onVisibilityChange() {
    if (disposed) return;
    if (isHidden()) clearTimer();
    else if (keepPolling) refresh();
  }

  function dispose() {
    disposed = true;
    queued = false;
    keepPolling = false;
    clearTimer();
  }

  return Object.freeze({ refresh, onVisibilityChange, dispose });
}
