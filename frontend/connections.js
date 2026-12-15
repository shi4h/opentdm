// parseConnections 只接受完整整数，避免空值、分数或超界配置变成零工作或无界并发。
export function parseConnections(value, maximum = 32) {
  if (!/^\d+$/.test(String(value).trim())) return null;
  const parsed = Number(value);
  return Number.isInteger(parsed) && parsed >= 1 && parsed <= maximum ? parsed : null;
}

// connectionSummary 区分已保存配置、本轮捕获配置与工作分块；安全降级不误报成待生效设置。
export function connectionSummary(task) {
  const configured = task.connections ?? 8;
  const running = task.runningConnections || 0;
  const pending = running > 0 && running !== configured ? `；本轮设置 ${running} 路，新设置下次开始／继续生效` : '';
  const fallback = task.restart ? '；该来源按单路下载' : '';
  return `配置上限 ${configured} 路${pending}${fallback}；工作分块 ${task.activeTransfers || 0}，等待资源 ${task.waitingResources || 0}`;
}

// installConnectionsDialog 在弹窗内编辑单任务并发配置，支持从行内按钮直接指定任务打开。
export function installConnectionsDialog({ call, isClosing, changed }) {
  let dialog;
  let input;
  let target;
  let writing = false;
  let revision = 0;

  function ensure() {
    if (dialog) return;
    document.body.append(document.querySelector('#connections-template').content.cloneNode(true));
    dialog = document.querySelector('#connections-dialog');
    input = document.querySelector('#task-connections-input');
    document.querySelector('#connections-close').addEventListener('click', () => { if (!writing) dialog.close(); });
    document.querySelector('#connections-x')?.addEventListener('click', () => { if (!writing) dialog.close(); });
    dialog.addEventListener('cancel', event => { if (writing) event.preventDefault(); });
    dialog.addEventListener('close', () => { if (dialog.open) return; revision++; target = undefined; });
    document.querySelector('#connections-form').addEventListener('submit', save);
  }

  function openFor(task) {
    if (!task || isClosing() || writing || task.operation || ['completed', 'finalizing'].includes(task.state)) return;
    ensure();
    target = task.id;
    revision++;
    input.max = task.provider ? 48 : 32;
    document.querySelector('#task-connections-max').textContent = `（1～${input.max}）`;
    const priority = document.querySelector('#task-priority');
    priority.value = task.priority ?? 1;
    priority.disabled = false;
    input.value = task.connections ?? 8;
    input.disabled = false;
    input.removeAttribute('aria-invalid');
    document.querySelector('#connections-save').disabled = false;
    document.querySelector('#task-connections-error').textContent = '';
    document.querySelector('#connections-task').textContent = task.filename;
    document.querySelector('#connections-note').textContent = task.state === 'downloading'
      ? `本轮设置 ${task.runningConnections || task.connections || 8} 路，活动 ${task.activeTransfers || 0} 路。并发上限下轮生效，优先级保存后生效。`
      : '设置将在下次开始／继续生效，不改变已有分块和断点。';
    dialog.showModal();
    input.focus();
  }

  async function save(event) {
    event.preventDefault();
    if (writing || !target) return;
    const connections = parseConnections(input.value, Number(input.max));
    const error = document.querySelector('#task-connections-error');
    if (connections === null) {
      error.textContent = `请输入 1～${input.max} 的整数。`;
      input.setAttribute('aria-invalid', 'true');
      input.focus();
      return;
    }
    const epoch = revision;
    const id = target;
    const priority = document.querySelector('#task-priority');
    writing = true;
    input.disabled = true;
    priority.disabled = true;
    document.querySelector('#connections-save').disabled = true;
    error.textContent = '';
    try {
      const result = await call({ id, connections, priority: Number(priority.value) });
      if (epoch === revision && dialog.open) {
        if (result.error) { error.textContent = result.error; input.setAttribute('aria-invalid', 'true'); }
        else dialog.close();
      }
      changed({ ...result, targetID: id });
    } catch {
      if (epoch === revision && dialog.open) error.textContent = '未能确认设置结果，请检查任务状态后重试。';
    } finally {
      writing = false;
      if (epoch === revision && dialog.open) {
        input.disabled = false;
        priority.disabled = false;
        document.querySelector('#connections-save').disabled = false;
        if (error.textContent) input.focus();
      }
    }
  }

  window.addEventListener('pagehide', () => { revision++; target = undefined; }, { once: true });
  return Object.freeze({ openFor });
}
