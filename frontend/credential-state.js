// createCredentialState 只保存配置状态与回执，Token 仅作为一次写入参数传递，不进入可渲染状态。
export function createCredentialState({ read, save, clear, render }) {
  let opened = false;
  let revision = 0;
  let writing = false;
  let state = { configured: false, canClear: false, busy: false, error: '', notice: '' };

  // publish 仅更新当前打开的窗口，关闭后的迟到结果不恢复旧提示或焦点。
  function publish() { if (opened) render({ ...state }); }

  // refresh 每次打开或写入结束后读取真实状态，版本号防止旧读取覆盖新的保存结果。
  async function refresh() {
    const epoch = ++revision;
    state = { ...state, busy: true };
    publish();
    try {
      const result = await read();
      // 可清除来自存储事实；仅输入格式错误不代表已经保存凭据，不能错误启用清除。
      if (opened && epoch === revision) state = { ...state, configured: result.configured, canClear: Boolean(result.configured || result.error), error: result.error || state.error };
    } catch { if (opened && epoch === revision) state.error = '无法读取 HF 凭据状态，请重新打开重试。'; }
    finally { if (opened && epoch === revision) { state.busy = writing; publish(); } }
  }

  // open 在旧写入未结束时保持禁用，等其完成后再核对，避免同一 Token 设置被并发覆盖。
  function open() {
    opened = true;
    revision++;
    state = { ...state, error: '', notice: '', busy: writing };
    if (writing) publish(); else refresh();
  }

  // close 使当前读取回执失效；已提交写入由后端完成，下一次打开重新读取事实。
  function close() { opened = false; revision++; }

  // update 对保存与清除统一互斥并核对回执；不将输入 Token 拼入任何异常文字或状态对象。
  async function update(kind, token) {
    if (!opened || state.busy || writing || (kind === 'clear' && !state.canClear)) return;
    writing = true;
    const epoch = ++revision;
    state = { ...state, busy: true, error: '', notice: '' };
    publish();
    try {
      const result = await (kind === 'save' ? save(token) : clear());
      if (opened && epoch === revision) state = { ...state, error: result.error || '', notice: result.error ? '' : result.notice || '设置已更新。' };
    } catch { if (opened && epoch === revision) state.error = '未能确认设置结果，请检查状态后重试。'; }
    finally {
      writing = false;
      if (opened) await refresh();
    }
  }
  return { open, close, save: token => update('save', token), clear: () => update('clear') };
}
