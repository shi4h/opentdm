import { matchesFilter } from './list-model.js';

// createControlSelection 将勾选集合与焦点行分开；筛选仅隐藏，任务消失才清除身份。
export function createControlSelection() {
  const ids = new Set();
  function toggle(id) { if (ids.has(id)) ids.delete(id); else ids.add(id); }
  // reconcile 只清理已不存在的记录，状态变化和顺序调整不转移勾选。
  function reconcile(tasks) { const existing = new Set(tasks.map(task => task.id)); for (const id of ids) if (!existing.has(id)) ids.delete(id); }
  function visible(tasks, filter) { return tasks.filter(task => ids.has(task.id) && matchesFilter(task, filter)); }
  // selectVisible 只改变当前分类，隐藏项仍保留但不会进入本次操作。
  function selectVisible(tasks, filter, checked) { for (const task of tasks) if (matchesFilter(task, filter)) { if (checked) ids.add(task.id); else ids.delete(task.id); } }
  return { toggle, reconcile, visible, selectVisible, has: id => ids.has(id), get size() { return ids.size; } };
}

// applicable 仅决定按钮是否有可执行目标；混合状态仍完整提交，由后端逐项裁决。
export function applicable(task, action) {
	if (action === 'Remove') return !task.operation || task.operation === 'removeFailed';
  if (task.removing) return false;
  if (action === 'Retry' && task.state === 'finalizing' && task.error) return !task.operation;
  if (task.operation) return false;
  return action === 'Pause' ? ['queued', 'downloading'].includes(task.state) : task.state === (action === 'Resume' ? 'paused' : 'failed');
}

// removalConfirmation 在打开确认框时冻结任务身份与名称；确认期间的筛选、状态刷新不能扩大删除范围。
export function removalConfirmation(targets) {
  return { targets: targets.map(task => ({ id: task.id, filename: task.filename, state: task.state })), unfinished: targets.filter(task => task.state !== 'completed').length };
}

// createControlRunner 点击时复制稳定身份和名称；迟到回执只属于该批，不读取新焦点或新筛选。
export function createControlRunner(invoke) {
  let busy = false;
  let last = null;
  async function run(action, targets) {
    if (busy || !targets.length) return null;
    const captured = targets.map(task => ({ id: task.id, filename: task.filename }));
    busy = true;
    try {
      const result = await invoke({ action, ids: captured.map(task => task.id) });
      if (result.error) last = { action, targets: captured, error: result.error, items: [] };
      else {
        // 缺失、重复或额外 ID 表示通信未知，不能借数组位置把回执归给其他任务。
        const byID = new Map((result.items || []).map(item => [item.id, item]));
        if (result.items?.length !== captured.length || byID.size !== captured.length || captured.some(task => !byID.has(task.id))) throw new Error('回执不完整');
        last = { action, targets: captured, items: captured.map(task => ({ ...task, ...byID.get(task.id) })) };
      }
    } catch { last = { action, targets: captured, error: '未能确认本次操作结果，请核对任务状态后重新选择操作。', items: [] }; }
    finally { busy = false; }
    return last;
  }
  return { run, get busy() { return busy; }, get last() { return last; } };
}
