import { parseConnections } from './connections.js';
import { setText } from './dom-text.js';
import { createBatchDraft } from './batch-model.js';
import { createSubmissionGate } from './submission-gate.js';

// installAddForm 统一单项与批量表单；列表只接收创建结果，不承担输入、重试身份和迟到回执管理。
export function installAddForm({ addDownload, addDownloads, chooseDirectory: selectDirectory, defaultDirectory, isClosing, accepted, feedback, refresh }) {
  let dialog;
  let form;
  let fields;
  let mode = 'single';
  let submission = '';
  let draft = null;
  let correction = null;
  let directoryPending = false;
  let disposed = false;
  // 提交闸门只在已知单项／批量之间选择，不能向平台发送任意服务名。
  const gate = createSubmissionGate({ invoke: (method, request) => {
    if (method === 'Add') return addDownload(request);
    if (method === 'AddBatch') return addDownloads(request);
    throw new Error('未知新增操作');
  }, changed: () => renderControls() });
  const element = id => document.getElementById(id);

  // locked 区分正在处理和结果未知；未知时锁住原输入，只允许确认同一请求或关闭表单。
  function locked() { const state = gate.state(); return state.busy || state.uncertain || directoryPending; }

  // ensure 只创建一个原生 dialog，避免批次增长导致重复表单和事件监听。
  function ensure() {
    if (dialog) return;
    document.body.append(element('add-template').content.cloneNode(true));
    dialog = element('add-dialog');
    form = element('add-form');
    fields = { url: form.elements.url, directory: form.elements.directory, filename: form.elements.filename, connections: form.elements.connections };
    element('cancel-add').addEventListener('click', () => dialog.close());
    element('choose-directory').addEventListener('click', chooseDirectory);
    element('add-single-mode').addEventListener('click', () => changeMode('single'));
    element('add-batch-mode').addEventListener('click', () => changeMode('batch'));
    element('batch-new').addEventListener('click', newBatch);
    element('batch-result-rows').addEventListener('click', resultAction);
    form.addEventListener('submit', submit);
    form.addEventListener('input', () => { if (!locked()) submission = ''; });
    dialog.addEventListener('close', () => {
      // 旧关闭事件不影响刚重开的表单；关闭只是隐藏，已提交工作由后端继续处理。
      if (dialog.open) return;
      element('add').focus();
      if (gate.state().busy) feedback('新增仍在处理；关闭表单不会取消本次提交。', false);
    });
  }

  // open 保留本次批次及未知请求，重开不会生成第二份提交或清空用户尚需修正的内容。
  function open() {
    if (isClosing() || disposed) return;
    ensure();
    if (!fields.directory.value) fields.directory.value = defaultDirectory() || '';
    renderControls();
    dialog.showModal();
    (locked() ? element('cancel-add') : mode === 'batch' ? element('batch-urls') : fields.url).focus();
  }

  // clearErrors 只清除当前输入提示，不清掉逐项已接收事实。
  function clearErrors() {
    setText(element('form-error'), '');
    setText(element('batch-urls-error'), '');
    element('batch-urls').removeAttribute('aria-invalid');
    for (const [name, field] of Object.entries(fields)) { setText(element(`${name}-error`), ''); field.removeAttribute('aria-invalid'); }
  }

  // showError 使用纯文本就近呈现；表单已关闭时只发全局回执，不重新打开或抢焦点。
  function showError(name, message) {
    if (name === 'urls' && mode !== 'batch') name = 'form';
    const field = name === 'urls' ? element('batch-urls') : fields[name];
    const output = name === 'urls' ? element('batch-urls-error') : field ? element(`${name}-error`) : element('form-error');
    setText(output, message);
    if (field) field.setAttribute('aria-invalid', 'true');
    if (dialog.open && !field?.disabled) (field || output).focus();
    if (!dialog.open) feedback(message, true);
  }

  // changeMode 保留原批次结果，显式切换单项模式才解除修正关联；在途或未知请求不能换模式。
  function changeMode(next) {
    if (locked()) return;
    mode = next;
    correction = null;
    submission = '';
    clearErrors();
    if (mode === 'batch' && draft) { fields.directory.value = draft.directory; fields.connections.value = draft.connections; }
    renderResults();
    renderControls();
  }

  // newBatch 是明确的新提交边界，旧已接收任务保持不动，只释放这一个表单中的结果与输入。
  function newBatch() {
    if (locked()) return;
    draft = null;
    correction = null;
    submission = '';
    element('batch-urls').value = '';
    fields.connections.value = '8';
    clearErrors();
    renderResults(); renderControls();
    element('batch-urls').focus();
  }

  // renderControls 共用目录和并发输入；有回执的批次冻结原输入，通过逐项修正或新一批表达修改意图。
  function renderControls() {
    if (!dialog || disposed) return;
    const state = gate.state();
    const blocked = locked();
    const batch = mode === 'batch';
    const received = draft ? draft.rows().filter(row => row.id).length : 0;
    const remaining = draft ? draft.rows().length - received : 0;
    for (const [name, field] of Object.entries(fields)) field.disabled = blocked || batch && (name === 'filename' || name === 'url');
    element('batch-urls').disabled = blocked;
    element('batch-urls').readOnly = Boolean(draft);
    element('choose-directory').disabled = blocked;
    setText(element('batch-input-title'), draft ? '本批次原始链接' : '下载链接');
    setText(element('batch-help'), draft ? '原链接只读；可调整未接收项的默认目录与并发。单独修正项保留自己的设置，成功项不重发。' : '空行会忽略。已接收项独立创建任务；关闭表单不取消本次提交。');
    element('single-source').hidden = batch;
    element('batch-source').hidden = !batch;
    element('single-filename').hidden = batch;
    for (const value of ['single', 'batch']) { const button = element(`add-${value}-mode`); button.disabled = blocked; button.setAttribute('aria-pressed', String(mode === value)); }
    element('batch-new').hidden = !batch || !draft;
    element('batch-new').disabled = blocked;
    element('submit-add').disabled = state.busy || directoryPending || batch && Boolean(draft) && !remaining && !state.uncertain;
    setText(element('submit-add'), state.busy ? '正在校验…' : state.uncertain ? '确认上次提交' : batch && draft ? remaining ? '重试未接收' : '已全部接收' : batch ? '批量添加' : correction ? '提交单项修正' : '开始下载');
    setText(element('cancel-add'), blocked || draft ? '关闭表单' : '取消');
    setText(element('submit-status'), state.busy ? '正在逐项校验，完成后列出结果。关闭表单不取消本次提交；退出应用会停止未接收部分。' : state.uncertain ? '结果未确认，原输入暂时锁定。再次提交只用于确认同一请求。' : correction ? `正在修正原批次第 ${draft.item(correction).line} 行。` : '');
    form.setAttribute('aria-busy', String(state.busy || directoryPending));
    for (const button of element('batch-result-rows').querySelectorAll('button')) button.disabled = blocked;
  }

  // renderResults 一次更新有限行数，不为批次另建常驻轮询；回执只按稳定键关联。
  function renderResults() {
    if (!dialog || disposed) return;
    const rows = draft?.rows() || [];
    element('batch-results').hidden = mode !== 'batch' || !rows.length;
    const tbody = element('batch-result-rows');
    tbody.replaceChildren();
    const received = rows.filter(row => row.id).length;
    setText(element('batch-summary'), `本批次 ${rows.length} 项：已接收 ${received}，未接收 ${rows.length - received}`);
    for (const row of rows) {
      const tr = document.createElement('tr');
      for (const text of [String(row.line), row.id ? '已接收' : row.error ? '未接收' : '待接收', row.id ? row.filename || '任务已创建' : row.error || '等待校验']) { const td = document.createElement('td'); td.textContent = text; tr.append(td); }
      const action = document.createElement('button');
      action.type = 'button'; action.dataset.key = row.key; action.dataset.action = row.id ? 'show' : 'correct';
      action.textContent = row.id ? '查看任务' : '单独修正';
      const td = document.createElement('td'); td.append(action); tr.append(td); tbody.append(tr);
    }
  }

  // resultAction 修正保留原条目身份，查看只选择已创建任务；不将表格行序号当作任务 ID。
  function resultAction(event) {
    const button = event.target.closest('button[data-key]');
    if (!button || locked() || !draft) return;
    const row = draft.rows().find(row => row.key === button.dataset.key);
    if (!row) return;
    if (button.dataset.action === 'show' && row.id) { accepted(row.id); dialog.close(); refresh(); return; }
    if (row.id) return;
    const item = draft.item(row.key);
    mode = 'single'; correction = row.key; submission = '';
    fields.url.value = item.url; fields.filename.value = item.filename || ''; fields.directory.value = item.directory; fields.connections.value = item.connections;
    clearErrors(); renderResults(); renderControls(); fields.url.focus();
  }

  // operation 校验当前表单并冻结请求；失败项覆盖参数会随原键保留，重试不会改变已接收条目。
  function operation() {
    if (!fields.directory.value.trim()) { showError('directory', '请选择保存目录'); return null; }
    const connections = parseConnections(fields.connections.value);
    if (connections === null) { showError('connections', '请输入 1～32 的整数。'); return null; }
    if (mode === 'batch') {
      if (!draft) draft = createBatchDraft({ text: element('batch-urls').value, directory: fields.directory.value.trim(), connections });
      else draft.defaults({ directory: fields.directory.value.trim(), connections });
      const request = draft.request();
      if (!request.items.length) return null;
      return { kind: 'batch', method: 'AddBatch', request };
    }
    if (!fields.url.value.trim()) { showError('url', '请输入 HTTP 或 HTTPS 下载链接'); return null; }
    const options = { url: fields.url.value.trim(), directory: fields.directory.value.trim(), filename: fields.filename.value, connections };
    if (correction) return { kind: 'correction', key: correction, method: 'AddBatch', request: draft.correct(correction, options) };
    submission ||= crypto.randomUUID();
    return { kind: 'single', method: 'Add', request: { submission, ...options } };
  }

  // handleReply 只处理已确认结果；批次部分失败保留成功行，单项修正沿同一批次回写。
  function handleReply(submitted, response) {
    if (submitted.kind === 'single') {
      if (response.error) { submission = ''; showError(response.field, response.error); return; }
      if (dialog.open) { accepted(response.id); dialog.close(); }
      submission = ''; fields.url.value = ''; fields.filename.value = ''; fields.connections.value = '8';
      feedback('任务已创建。', false);
      return;
    }
    if (response.error) { showError(response.field, response.error); return; }
    draft.apply(response);
    if (submitted.kind === 'correction') {
      const item = response.items[0];
      if (!item.id) { showError(item.field, item.error); return; }
      mode = 'batch'; correction = null;
      fields.directory.value = draft.directory; fields.connections.value = draft.connections;
    }
    renderResults();
    const rows = draft.rows(); const count = rows.filter(row => row.id).length;
    feedback(`本批次已接收 ${count}/${rows.length} 项；重新打开新增可查看逐项结果。`, count !== rows.length);
    if (dialog.open) element('batch-summary').focus();
  }

  // submit 关闭不撤销请求；重开仍是同一份表单，不允许在旧请求未确认时开始新内容。
  async function submit(event) {
    event.preventDefault();
    if (gate.state().busy || directoryPending || isClosing() || disposed) return;
    clearErrors();
    let submitted;
    try { submitted = gate.state().uncertain ? undefined : operation(); }
    catch (error) { showError('urls', error.message); return; }
    if (!submitted && !gate.state().uncertain) return;
    renderResults();
    const outcome = await gate.send(submitted);
    if (disposed || !outcome) return;
    if (outcome.unknown) showError('form', '未能确认提交结果。请再次提交确认原请求，不会重复创建已接收任务。');
    else handleReply(outcome.operation, outcome.response);
    renderControls(); refresh();
  }

  // chooseDirectory 目录选择器期间禁止提交和模式变化；取消保持旧值，不覆盖已接收批次的共同参数。
  async function chooseDirectory() {
    if (locked()) return;
    directoryPending = true; renderControls();
    try { const directory = await selectDirectory({ current: fields.directory.value }); if (directory) { fields.directory.value = directory; submission = ''; } }
    catch { showError('directory', '目录选择器未能打开，请重新选择或输入完整路径'); }
    finally { directoryPending = false; renderControls(); }
  }
  element('add').addEventListener('click', open);
  element('empty-add').addEventListener('click', open);
  window.addEventListener('pagehide', () => { disposed = true; }, { once: true });
}
