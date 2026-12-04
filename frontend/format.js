export const stateNames = { queued: '排队', downloading: '下载中', paused: '已暂停', completed: '已完成', failed: '失败', finalizing: '完成处理中' };

// transferMetrics 处理零长度和完成阶段；100% 不等于发布完成，校验发布时不显示旧吞吐与 ETA。
export function transferMetrics(task) {
  const percent = task.size > 0 ? Math.min(100, task.downloaded / task.size * 100) : task.state === 'completed' ? 100 : 0;
  return { percent, speed: task.state === 'finalizing' ? 0 : task.speed, remaining: task.state === 'finalizing' ? -1 : task.remaining };
}

// taskState 将未完成的操作明确展示，尤其保存失败不能因为内存状态已停止就显示“已暂停”。
export function taskState(task) {
  const operations = { pausing: '暂停并保存中…', checking: '校验断点中…', saveFailed: '停止后保存失败', removing: '正在删除任务…', removeFailed: '删除未完成' };
  return operations[task.operation] || (task.state === 'downloading' && task.retry?.waiting > 0 ? '自动重试等待' : stateNames[task.state]);
}

// errorTime 对早期记录缺失的时间明确留空；有效时间转换为系统本地时间便于定位发生时刻。
export function errorTime(value) {
  if (!value || value.startsWith('0001-')) return '未记录';
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '未记录' : date.toLocaleString('zh-CN', { hour12: false });
}

// retryNotice 使用当前等待快照的上限，旧版固定三次文案会误报新预算，缺失时不猜测历史值。
export function retryNotice(task) {
  const retry = task.retry;
  const limit = retry?.limit > 0 ? `，总上限 ${retry.limit} 次` : '';
  return retry?.waiting > 0 ? `${retry.waiting} 个分块等待重试，下一次为第 ${retry.attempt} 次${limit}（${retry.delaySeconds === undefined ? errorTime(retry.at) : `退避 ${retry.delaySeconds} 秒`}）。` : '';
}

// failureAttempts 只展示该次失败已保存的事实；历史记录缺少预算时不能套用新版十二次上限。
export function failureAttempts(task) {
  if (!task.errorChunk) return '不适用或未记录';
  const limit = task.errorAttemptLimit > 0 ? `，总上限 ${task.errorAttemptLimit} 次` : '，上限未记录';
  return `第 ${task.errorChunk} 块，已尝试 ${task.errorAttempts} 次${limit}`;
}

// bytes 采用二进制单位展示大小和吞吐量，零值和未知值保持明确。
export function bytes(value) {
  if (!Number.isFinite(value) || value < 0) return '—';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let index = 0;
  while (value >= 1024 && index < units.length - 1) { value /= 1024; index++; }
  return `${value.toFixed(index === 0 ? 0 : 1)} ${units[index]}`;
}

// remaining 仅在有实际速度时显示预计时间，排队和完成阶段不冒充零秒完成。
export function remaining(seconds) {
  if (!Number.isFinite(seconds) || seconds < 0) return '—';
  if (seconds < 60) return `${Math.ceil(seconds)} 秒`;
  if (seconds < 3600) return `${Math.ceil(seconds / 60)} 分钟`;
  return `${(seconds / 3600).toFixed(1)} 小时`;
}
