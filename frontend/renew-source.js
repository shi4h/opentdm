// 只使用打开时的任务 ID 与代次。候选地址留在输入框中，关闭即清空。
export function installRenewDialog({ call, isClosing, add, changed }) {
  const dialog = document.querySelector('#renew-dialog');
  const form = document.querySelector('#renew-form');
  const url = document.querySelector('#renew-url');
  const status = document.querySelector('#renew-status');
  const error = document.querySelector('#renew-error');
  const restart = document.querySelector('#renew-restart');
  const consent = document.querySelector('#renew-consent');
  const discard = document.querySelector('#renew-discard');
  const save = document.querySelector('#renew-save');
  const create = document.querySelector('#renew-new');
  let target;
  let pending = false;

  function updateActions() {
    const restarting = !consent.hidden && discard.checked;
    restart.hidden = !restarting;
    save.hidden = restarting;
  }

  function reset() {
    consent.hidden = true;
    discard.checked = false;
    updateActions();
    status.textContent = '确认文件版本一致后，将从已保存的断点继续下载。';
    error.textContent = '';
  }

  function openFor(task) {
    if (!task?.canRenew || task.operation || pending || isClosing()) return;
    target = { id: task.id, generation: task.generation };
    document.querySelector('#renew-name').textContent = task.filename;
    form.reset();
    reset();
    dialog.showModal();
    url.focus();
  }

  async function submit(fromStart) {
    if (!target || pending || isClosing() || !form.reportValidity()) return;
    pending = true;
    for (const control of form.elements) control.disabled = true;
    status.textContent = '正在校验新地址…';
    error.textContent = '';
    try {
      const result = await call({ ...target, url: url.value.trim(), restart: fromStart });
      if (result.error) {
        reset();
        status.textContent = '';
        error.textContent = result.error;
        consent.hidden = !result.canRestart;
      } else {
        dialog.close();
        changed(result.notice);
      }
    } catch {
      reset();
      status.textContent = '';
      error.textContent = '操作结果尚未确认，请核对任务状态。';
    } finally {
      pending = false;
      for (const control of form.elements) control.disabled = false;
    }
  }

  url.addEventListener('input', reset);
  discard.addEventListener('change', updateActions);
  form.addEventListener('submit', event => {
    event.preventDefault();
    if (!save.hidden) submit(false);
  });
  restart.addEventListener('click', () => {
    if (!consent.hidden && discard.checked) submit(true);
  });
  create.addEventListener('click', () => {
    const source = url.value.trim();
    dialog.close();
    add(source);
  });
  for (const id of ['renew-cancel', 'renew-close']) {
    document.getElementById(id).addEventListener('click', () => dialog.close());
  }
  dialog.addEventListener('cancel', event => { if (pending) event.preventDefault(); });
  dialog.addEventListener('close', () => {
    if (dialog.open) return;
    target = undefined;
    form.reset();
  });
  return { openFor };
}
