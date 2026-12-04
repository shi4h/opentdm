/** 协议错误表示结果不能可靠解释，不能释放提交闸门或伪造业务拒绝。 */
export class BridgeError extends Error {
  constructor(message = '桌面返回结果无法确认，请使用原请求重试。', code = 'RESULT_UNKNOWN') {
    super(message);
    this.name = 'BridgeError';
    this.code = code;
  }
}

/** 只接受普通对象和固定类型，错误不回显可能包含令牌或 URL 的原始值。 */
function record(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new BridgeError();
  return value;
}
/** 核对必需文本字段，空字符串仍可表达明确无错误或无选择。 */
function text(value) { if (typeof value !== 'string') throw new BridgeError(); return value; }
/** 核对真假值，避免字符串 false 在页面中被误当成已配置或已完成。 */
function boolean(value) { if (typeof value !== 'boolean') throw new BridgeError(); return value; }
/** 可选时间仅接受空值或字符串，不把未记录时间伪造成当前时刻。 */
function time(value) { if (value !== null && value !== undefined) text(value); }

/** 集中处理 Rust 整数编码；越界数值或十进制字符串明确拒绝，禁止舍入后进入页面。 */
export function safeInteger(value, minimum = 0, maximum = Number.MAX_SAFE_INTEGER) {
  let parsed = value;
  if (typeof value === 'string' && /^-?\d+$/.test(value)) {
    const exact = BigInt(value);
    if (exact < BigInt(minimum) || exact > BigInt(maximum)) throw new BridgeError('桌面数值超出可安全显示范围。');
    parsed = Number(exact);
  }
  if (!Number.isSafeInteger(parsed) || parsed < minimum || parsed > maximum) throw new BridgeError('桌面数值超出可安全显示范围。');
  return parsed;
}

/** 对嵌套数值先做通用检查，防止未知新增字段夹带非有限值或不安全整数。 */
export function safeWire(value) {
  if (typeof value === 'number' && (!Number.isFinite(value) || Math.abs(value) > Number.MAX_SAFE_INTEGER)) throw new BridgeError('桌面数值超出可安全显示范围。');
  if (Array.isArray(value)) return value.map(safeWire);
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, safeWire(item)]));
  return value;
}

/** 校验选择版本与身份；列表和详情分别调用此函数但不共享版本序列。 */
export function selection(value) {
  record(value); text(value.id);
  return { ...value, revision: safeInteger(value.revision) };
}

/** 验证任务投影，不把网络进度、历史错误和持久保存状态互相代换。 */
function taskView(value, detail = false) {
  const task = { ...record(value) };
  for (const key of ['id', 'filename', 'directory', 'state', 'operation', 'notice', 'error', 'errorStage']) text(task[key]);
  if (!task.id || !['queued', 'downloading', 'paused', 'finalizing', 'completed', 'failed'].includes(task.state)) throw new BridgeError();
  for (const key of ['removing', 'ranges', 'restart']) boolean(task[key]);
  // 字节与计数逐字段归一化，未来后端可用十进制字符串而不改变页面计算规则。
  for (const key of ['size', 'downloaded', 'speed', 'errorChunk', 'errorAttempts', 'errorAttemptLimit']) task[key] = safeInteger(task[key]);
  task.remaining = safeInteger(task.remaining, -1);
  task.connections = safeInteger(task.connections, 1, 32);
  for (const key of ['runningConnections', 'activeTransfers', 'waitingResources']) task[key] = safeInteger(task[key], 0, 32);
  time(task.errorAt);
  task.retry = { ...record(task.retry) };
  for (const key of ['waiting', 'attempt', 'limit']) task.retry[key] = safeInteger(task.retry[key]);
  time(task.retry.at);
  // 详情区间保持闭区间语义，声明有效长度不能超过该区间，也不能发生整数溢出。
  if (detail) {
    if (!Array.isArray(task.chunks)) throw new BridgeError();
    task.chunks = task.chunks.map(item => {
      const chunk = { ...record(item), start: safeInteger(item.start), end: safeInteger(item.end), downloaded: safeInteger(item.downloaded) };
      boolean(chunk.complete); text(chunk.state);
      if (chunk.end < chunk.start || !Number.isSafeInteger(chunk.end - chunk.start + 1) || chunk.downloaded > chunk.end - chunk.start + 1) throw new BridgeError();
      return chunk;
    });
  }
  return task;
}

/** 列表事件与主动读取共用同一个信封校验，迟到版本由刷新控制器统一裁决。 */
export function listSnapshot(value) {
  record(value); const view = { ...record(value.view) };
  if (!Array.isArray(view.tasks)) throw new BridgeError();
  text(view.defaultDirectory); text(view.storageError); boolean(view.closing);
  view.tasks = view.tasks.map(task => taskView(task));
  if (new Set(view.tasks.map(task => task.id)).size !== view.tasks.length) throw new BridgeError();
  return { ...value, revision: safeInteger(value.revision, 1), view };
}

/** 空态仍携带选择版本；有详情时身份必须与同次选择一致，防止串任务。 */
export function currentDetails(value) {
  const snapshot = selection(value);
  if (snapshot.task !== null) {
    snapshot.task = taskView(snapshot.task, true);
    if (snapshot.task.id !== snapshot.id) throw new BridgeError();
  }
  return snapshot;
}

/** 已知动作结果只通过规范回执返回，缺失 error 不等于成功。 */
export function actionResult(value) { record(value); text(value.error); text(value.notice); return value; }
/** 新增成功必须有任务 ID，已知拒绝必须有明确错误；不补造身份。 */
export function addResult(value) {
  record(value); text(value.id); text(value.field); text(value.error);
  if ((!value.error && !value.id) || (value.error && value.id)) throw new BridgeError();
  return value;
}

/** 完整批次按 key 核对且任务 ID 唯一，信封拒绝不要求伪造逐项结果。 */
export function batchAddResult(value, request) {
  record(value); text(value.error); text(value.field);
  if (value.error) return value;
  if (!Array.isArray(value.items) || value.items.length !== request.items.length) throw new BridgeError();
  const keys = new Set(request.items.map(item => item.key));
  const ids = new Set();
  const items = value.items.map(item => {
    addResult(item); text(item.key); text(item.filename);
    const index = safeInteger(item.index, 0, Math.max(0, request.items.length - 1));
    if (!keys.delete(item.key) || request.items[index]?.key !== item.key || (item.id && ids.has(item.id))) throw new BridgeError();
    if (item.id) ids.add(item.id);
    return { ...item, index };
  });
  const accepted = safeInteger(value.accepted); const rejected = safeInteger(value.rejected);
  if (keys.size || accepted !== ids.size || rejected !== items.length - ids.size) throw new BridgeError();
  return { ...value, items, accepted, rejected };
}

/** 控制回执与点击时的目标一一对应，不能以当前焦点或数组位置猜测缺失结果。 */
export function controlResult(value, request) {
  record(value); text(value.error);
  if (value.error) return value;
  if (!Array.isArray(value.items) || value.items.length !== request.ids.length) throw new BridgeError();
  const ids = new Set(request.ids);
  for (const item of value.items) { actionResult(item); text(item.id); if (!ids.delete(item.id)) throw new BridgeError(); }
  if (ids.size) throw new BridgeError();
  return value;
}

/** 凭据状态只表达配置可读性，有 error 时页面不得解释为已经取得远端权限。 */
export function credentialStatus(value) { record(value); boolean(value.configured); text(value.error); return value; }
/** 启动信息不携带目录或凭据，页面据此禁用未接入的能力。 */
export function bootstrapStatus(value) { record(value); boolean(value.downloadsReady); text(value.version); text(value.message); return value; }
/** 无返回值命令只允许空结果，目录取消则由 stringResult 的空字符串表达。 */
export function voidResult(value) { if (value !== null && value !== undefined) throw new BridgeError(); }
/** 目录取消保留空字符串，不将异常归一化为用户取消。 */
export function stringResult(value) { return text(value); }
