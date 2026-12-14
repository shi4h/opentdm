import { createControlRunner, removalConfirmation } from './control-model.js';

const actionNames = { Pause: '暂停', Resume: '继续', Retry: '重试', Remove: '删除任务' };

// installBatchControls 将批量回执独立于当前焦点展示；一个在途调用复用现有刷新入口，不增加定时轮询。
export function installBatchControls({ call, refresh, changed }) {
  const runner = createControlRunner(call);
  const element = id => document.getElementById(id);
  const dialog = element('control-results-dialog');
  let page = 0;
  let removal = null;
  const confirmation = element('remove-dialog');

  function renderPage() {
    const result = runner.last;
    if (!result) return;
    const items = result.error ? result.targets.map(task => ({ ...task, error: result.error })) : result.items;
    const maxPage = Math.max(0, Math.ceil(items.length / 100) - 1);
    page = Math.min(page, maxPage);
    element('control-results-summary').textContent = `本次${actionNames[result.action]}：共 ${items.length} 项`;
    element('control-results-note').textContent = result.action === 'Remove'
      ? '成功表示任务记录与临时分块已清理，最终文件仍保留。失败项保留在列表中，可处理原因后重试删除。'
      : '结果对应点击时的任务；继续或重试成功表示已校验并入队，下载进度以列表为准。';
    element('control-result-rows').replaceChildren();
    for (const item of items.slice(page * 100, (page + 1) * 100)) {
      const row = document.createElement('tr');
      for (const value of [item.filename, item.error ? '未成功' : '成功', item.error || item.notice || '已校验并入队']) {
        const cell = document.createElement('td');
        cell.textContent = value;
        row.append(cell);
      }
      row.cells[0].title = `任务 ID：${item.id}`;
      element('control-result-rows').append(row);
    }
    element('control-page').textContent = `第 ${page + 1} / ${maxPage + 1} 页`;
    element('control-prev').disabled = page === 0;
    element('control-next').disabled = page === maxPage;
    element('control-results-table').scrollTop = 0;
  }

  function confirmRemoval(targets) {
    if (runner.busy || removal || !targets.length) return;
    removal = removalConfirmation(targets);
    element('remove-summary').textContent = targets.length === 1
      ? `删除任务“${targets[0].filename}”？`
      : `删除选中的 ${removal.targets.length} 个任务？`;
    element('remove-consequence').textContent = removal.unfinished > 0
      ? `其中 ${removal.unfinished} 项尚未完成，删除后将清理临时分块与断点；已完成的最终文件会保留。`
      : '仅删除任务记录，已下载完成的最终文件会保留在原目录。';
    element('remove-consequence').textContent += ' 相关播放会话将结束。';
    const names = removal.targets.slice(0, 10).map(task => task.filename).join('、');
    element('remove-targets').textContent = names + (removal.targets.length > 10 ? ` 等 ${removal.targets.length} 项` : '');
    confirmation.showModal();
    element('remove-cancel').focus();
    changed();
  }

  element('remove-cancel').addEventListener('click', () => confirmation.close());
  confirmation.addEventListener('close', () => {
    if (!confirmation.open) { removal = null; changed(); }
  });
  element('remove-confirm').addEventListener('click', () => {
    if (!removal || runner.busy) return;
    const targets = removal.targets;
    removal = null;
    confirmation.close();
    run('Remove', targets);
  });

  async function run(action, targets) {
    if (runner.busy || !targets.length) return;
    element('control-feedback').hidden = false;
    element('control-results-open').disabled = true;
    element('control-status').textContent = `正在${actionNames[action]} ${targets.length} 个任务…`;
    const waiting = runner.run(action, targets);
    changed();
    refresh();
    const result = await waiting;
    if (result) {
      const failed = result.items.filter(item => item.error).length;
      element('control-status').textContent = result.error
        ? `本次${actionNames[action]} ${result.targets.length} 项：${result.error}`
        : `本次${actionNames[action]} ${result.targets.length} 项：成功 ${result.items.length - failed}，未成功 ${failed}。`;
      page = 0;
      element('control-results-open').disabled = false;
    }
    changed();
    refresh();
  }

  element('control-results-open').addEventListener('click', () => { renderPage(); dialog.showModal(); element('control-results-summary').focus(); });
  element('control-results-close').addEventListener('click', () => dialog.close());
  element('control-results-x')?.addEventListener('click', () => dialog.close());
  element('control-feedback-dismiss')?.addEventListener('click', () => { element('control-feedback').hidden = true; });
  dialog.addEventListener('close', () => {
    const openBtn = element('control-results-open');
    if (openBtn && !openBtn.disabled && !element('control-feedback').hidden) openBtn.focus();
  });
  element('control-prev').addEventListener('click', () => { page--; renderPage(); });
  element('control-next').addEventListener('click', () => { page++; renderPage(); });
  return { run, confirmRemoval, get busy() { return runner.busy || Boolean(removal); } };
}
