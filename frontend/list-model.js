import { stateNames } from './format.js';

// matchesFilter 将排队、传输与完成处理统一归入“下载中”，左右计数及行可见性使用同一口径。
export function matchesFilter(task, filter) {
  if (filter === '全部任务') return true;
  // 待清理失败必须可见，不能继续伪装为完成或可恢复暂停；正在删除只在全部任务中展示。
  if (task.removing) return filter === '失败' && task.operation === 'removeFailed';
  if (filter === '下载中') return ['queued', 'downloading', 'finalizing'].includes(task.state);
  return stateNames[task.state] === filter;
}

// visibleSelection 保留选择身份，但不允许工具栏操作被当前分类隐藏的任务。
export function visibleSelection(tasks, filter, id) {
  return tasks.find(task => task.id === id && matchesFilter(task, filter));
}

// listSummary 返回全局统计；切换分类只改变可见行，不改变底部全部任务和实际传输速度。
export function listSummary(tasks) {
  const counts = Object.fromEntries(['全部任务', '下载中', '已暂停', '已完成', '失败'].map(filter => [filter, 0]));
  let speed = 0;
  for (const task of tasks) {
    counts['全部任务']++;
    // 只有仍在传输的任务贡献速度，暂停/完成处理的历史速度不能残留到总速度中。
    if (matchesFilter(task, '下载中')) counts['下载中']++;
    else if (task.removing) { if (task.operation === 'removeFailed') counts['失败']++; }
    else if (stateNames[task.state] in counts) counts[stateNames[task.state]]++;
    if (task.state === 'downloading') speed += Math.max(0, task.speed);
  }
  return { counts, speed };
}
