import { applicable } from './control-model.js';

const labels = { Pause: '暂停', Resume: '继续', Retry: '重试', Remove: '删除任务' };

// controlPresentation 先确定单项或批量语义再生成最终按钮状态，避免每次刷新先写单项再覆盖批量而反复重建文字节点。
export function controlPresentation({ task, targets, pending, busy, hasPending, closing, storageError }) {
  const locked = Boolean(busy || closing || storageError);
  if (targets.length) {
    const result = {};
    for (const action of Object.keys(labels)) {
      result[action] = { text: `${labels[action]} (${targets.length})`, disabled: locked || hasPending || !targets.some(task => applicable(task, action)) };
    }
    // 批量提示必须依据本次可见勾选集合，不能借焦点任务决定其他目标是否从头下载。
    result.Resume.title = targets.some(task => task.restart && task.downloaded < task.size) ? '核对所选任务断点；不支持安全续传的任务将从头下载' : '核对所选任务断点后继续下载';
    return result;
  }
  const blocked = Boolean(!task || pending || task.operation || locked);
  return {
    Pause: { text: pending === 'Pause' || task?.operation === 'pausing' ? '暂停中…' : '暂停', disabled: blocked || !['queued', 'downloading'].includes(task.state) },
    Resume: { text: pending === 'Resume' || task?.operation === 'checking' && task.state === 'paused' ? '校验中…' : '继续', disabled: blocked || task.state !== 'paused',
      title: task?.restart && task.downloaded < task.size ? '源不支持 Range 或没有版本标识，继续将从头下载' : '核对断点后继续下载' },
    Retry: { text: pending === 'Retry' || task?.operation === 'checking' && task.state === 'failed' ? '校验中…' : '重试', disabled: blocked || !applicable(task, 'Retry') },
    // 待清理失败可以再次删除，仍沿用原约束，不能因统一渲染而把删除入口一起永久禁用。
    Remove: { text: task?.operation === 'removing' ? '正在删除…' : task?.operation === 'removeFailed' ? '重试删除' : '删除任务',
      disabled: Boolean(!task || locked || hasPending || !applicable(task, 'Remove')) },
  };
}
