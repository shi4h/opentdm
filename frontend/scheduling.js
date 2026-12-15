import { scheduling } from './bridge/contracts.js';

export function installScheduling(call, feedback, isClosing = () => false) {
  const dialog = document.querySelector('#schedule-dialog');
  const form = document.querySelector('#schedule-form');
  const fields = document.querySelector('#schedule-fields');
  const error = document.querySelector('#schedule-error');
  const save = document.querySelector('#schedule-save');
  const cancelBtn = document.querySelector('#schedule-cancel');
  const closeBtn = document.querySelector('#schedule-x');
  let busy = false;
  function group(id, entries, min, max) {
    const row = document.querySelector(`#schedule-${id}`);
    for (const [name, title] of Object.entries(entries)) {
      const label = document.createElement('label');
      label.textContent = title;
      const input = document.createElement('input');
      Object.assign(input, { name, type: 'number', required: true, min, max, step: 1 });
      label.append(input);
      row.append(label);
    }
  }
  group('tasks', { tasks: '全局', httpTasks: 'HTTP / HF', cloudTasks: '网盘', ftpTasks: 'FTP', hlsTasks: 'HLS', btTasks: 'BT' }, 1, 6);
  group('limits', { service: '每家网盘', account: '每个账号' }, 1, 60);
  group('limits', { host: '每台主机', perTask: '单个任务' }, 1, 48);
  group('rates', { downloadKib: '下载', uploadKib: 'BT 上传', writeKib: '磁盘写入' }, 0, 1048576);
  function close() { if (!busy) dialog.close(); }
  cancelBtn.onclick = close;
  closeBtn.onclick = close;
  dialog.oncancel = event => { if (busy) event.preventDefault(); };
  async function update(config) {
    if (busy) return;
    busy = fields.disabled = save.disabled = cancelBtn.disabled = closeBtn.disabled = true;
    error.textContent = '';
    try {
      const result = await call({ config });
      for (const [name, value] of Object.entries(result)) {
        const field = form.elements.namedItem(name);
        if (field.type === 'checkbox') field.checked = value;
        else field.value = value;
      }
      if (config) {
        dialog.close();
        feedback('调度设置已保存。', false);
      }
      fields.disabled = save.disabled = false;
    } catch {
      error.textContent = '调度设置未确认，请重新打开核对。';
    } finally {
      busy = cancelBtn.disabled = closeBtn.disabled = false;
    }
  }
  form.onsubmit = event => {
    event.preventDefault();
    const config = {};
    for (const input of fields.querySelectorAll('input')) {
      config[input.name] = input.type === 'checkbox' ? input.checked : input.valueAsNumber;
    }
    try { update(scheduling(config)); }
    catch { error.textContent = '请输入范围内的整数，限速可填 0 或至少 16 KiB/s。'; }
  };
  return () => { if (isClosing()) return; dialog.showModal(); update(null); };
}
