export const stateNames = { queued: '排队', downloading: '下载中', paused: '已暂停', completed: '已完成', failed: '失败', merging: '合并中' };

// taskState 将未完成的操作明确展示，尤其保存失败不能因为内存状态已停止就显示“已暂停”。
export function taskState(task) {
  const operations = { pausing: '暂停并保存中…', checking: '校验断点中…', saveFailed: '停止后保存失败' };
  return operations[task.operation] || (task.state === 'downloading' && task.retry?.waiting > 0 ? '自动重试等待' : stateNames[task.state]);
}

// errorTime 对早期记录缺失的时间明确留空；有效时间转换为系统本地时间便于定位发生时刻。
export function errorTime(value) {
  if (!value || value.startsWith('0001-')) return '未记录';
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '未记录' : date.toLocaleString('zh-CN', { hour12: false });
}

// retryNotice 展示实际等待的分块数及其下一次尝试，三次预算按分块计算，不能解释为总请求数。
export function retryNotice(task) {
  return task.retry?.waiting > 0 ? `${task.retry.waiting} 个分块等待自动重试，最近一次为第 ${task.retry.attempt}/3 次尝试（${errorTime(task.retry.at)}）。` : '';
}

// bytes 采用二进制单位展示大小和吞吐量，零值和未知值保持明确。
export function bytes(value) {
  if (!Number.isFinite(value) || value < 0) return '—';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let index = 0;
  while (value >= 1024 && index < units.length - 1) { value /= 1024; index++; }
  return `${value.toFixed(index === 0 ? 0 : 1)} ${units[index]}`;
}

// remaining 仅在有实际速度时显示预计时间，排队和合并阶段不冒充零秒完成。
export function remaining(seconds) {
  if (!Number.isFinite(seconds) || seconds < 0) return '—';
  if (seconds < 60) return `${Math.ceil(seconds)} 秒`;
  if (seconds < 3600) return `${Math.ceil(seconds / 60)} 分钟`;
  return `${(seconds / 3600).toFixed(1)} 小时`;
}
