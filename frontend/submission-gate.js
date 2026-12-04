// validReply 将缺失或不完整回执视为通信未知，不能因为 Promise 成功结束就丢弃重发身份。
function validReply(operation, response) {
  if (!response || typeof response !== 'object') return false;
  if (typeof response.error === 'string' && response.error) return true;
  if (operation.method === 'Add') return typeof response.id === 'string' && Boolean(response.id);
  if (!Array.isArray(response.items) || response.items.length !== operation.request.items.length) return false;
  const keys = new Set(operation.request.items.map(item => item.key));
  for (const item of response.items) {
    if (!keys.delete(item.key) || !(typeof item.id === 'string' && item.id || typeof item.error === 'string' && item.error)) return false;
  }
  return keys.size === 0;
}

// createSubmissionGate 锁定一份未确认请求；通信失败后的重发使用原身份和原参数，不生成第二次提交。
export function createSubmissionGate({ invoke, changed = () => {} }) {
  let busy = false;
  let pending = null;
  let uncertain = false;
  // state 仅公开是否在处理或需要确认，不将包含原始链接的请求传给状态提示。
  function state() { return { busy, uncertain }; }

  // send 对重复点击去重，确定回执后才释放冻结请求；业务拒绝与通信未知严格区分。
  async function send(operation) {
    if (busy) return null;
    if (!pending) pending = structuredClone(operation);
    if (!pending) throw new Error('没有可确认的提交');
    busy = true;
    changed(state());
    const submitted = pending;
    try {
      const response = await invoke(submitted.method, submitted.request);
      if (!validReply(submitted, response)) throw new Error('提交回执不完整');
      pending = null;
      uncertain = false;
      return { operation: submitted, response };
    } catch {
      uncertain = true;
      return { operation: submitted, unknown: true };
    } finally { busy = false; changed(state()); }
  }
  return { state, send };
}
