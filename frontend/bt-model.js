// BT 任务状态与预览选择的纯逻辑模块，供页面与 Node 单元测试共用。
// 小范围同时覆盖 UDP 和 HTTPS，避免 UDP 受限时只能依赖 DHT。
const extraTrackers = [
  'udp://tracker.opentrackr.org:1337/announce',
  'udp://open.stealth.si:80/announce',
  'udp://tracker.torrent.eu.org:451/announce',
  'https://tracker.aburaya.live/announce',
  'https://tracker.nekomi.cn/announce',
];

/** 构造用户可选的公共发现链接。已有 Tracker、超过桌面限制或格式不符时返回空串。 */
export function publicTrackerMagnet(link) {
  if (!/^magnet:\?/i.test(link) || link.length > 8192) return '';
  const url = new URL(link);
  // 不把带私有 Tracker 的任务扩散到其他站点，也不重编码原始参数。
  if (![...url.searchParams.getAll('xt')].some(value => value.startsWith('urn:btih:'))) return '';
  if ([...url.searchParams.keys()].some(key => key.toLowerCase() === 'tr')) return '';
  const suffix = extraTrackers.map(value => '&tr=' + encodeURIComponent(value)).join('');
  // 片段不属于查询参数，追加位置必须在 # 前面。
  const candidate = link.replace(/(?=#|$)/, suffix);
  return new TextEncoder().encode(candidate).length <= 8192 ? candidate : '';
}

export const btStateNames = Object.freeze({
  paused: '已暂停',
  downloading: '下载中',
  completed: '已完成',
  failed: '失败',
  removing: '待完成删除',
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

/** 下载中刷新进度。待用户重试的删除通过操作回执和事件刷新。 */
export function hasActiveBtTasks(rows) {
  return Array.isArray(rows) && rows.some(row => row.state === 'downloading');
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
    ? `BT 任务已删除；保留了 ${kept} 项文件或目录。`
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
