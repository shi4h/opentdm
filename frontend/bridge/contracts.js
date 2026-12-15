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
  if (task.provider != null && !['quark', 'uc', 'aliyun', 'xunlei'].includes(task.provider)) throw new BridgeError();
  if (task.group != null && !/^[0-9a-f]{32}$/.test(text(task.group))) throw new BridgeError();
  if (task.canRenew !== undefined) {
    boolean(task.canRenew);
    task.generation = safeInteger(task.generation);
    if (task.canRenew && (task.removing || !['paused', 'failed'].includes(task.state))) throw new BridgeError();
  }
  // 字节与计数逐字段归一化，未来后端可用十进制字符串而不改变页面计算规则。
  for (const key of ['size', 'downloaded', 'speed', 'errorChunk', 'errorAttempts', 'errorAttemptLimit']) task[key] = safeInteger(task[key]);
  task.remaining = safeInteger(task.remaining, -1);
  const maximum = task.provider ? 48 : 32;
  task.priority = safeInteger(task.priority ?? 1, 0, 2);
  task.connections = safeInteger(task.connections, 1, maximum);
  for (const key of ['runningConnections', 'activeTransfers', 'waitingResources']) task[key] = safeInteger(task[key], 0, maximum);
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

export function playback(value, request = {}) {
  record(value);
  const error = text(value.error);
  if (error || ['stop', 'save'].includes(request.action)) return { error };
  if (request.action === 'play') {
    const address = value.address;
    if (request.internal) {
      const match = /^http:\/\/127\.0\.0\.1:([1-9]\d{0,4})\/[a-f0-9]{32}$/.exec(text(address));
      if (!match || Number(match[1]) > 65535) throw new BridgeError();
    } else if (address !== null) throw new BridgeError();
    return { error, address, session: safeInteger(value.session, 1), position: safeInteger(value.position) };
  }
  if (request.action === 'position') return { error, position: safeInteger(value.position) };
  if (request.action === 'history') {
    if (!Array.isArray(value.history) || value.history.length > 50) throw new BridgeError();
    return { error, history: value.history.map(item => ({
      id: text(record(item).id), name: text(item.name), generation: safeInteger(item.generation),
      position: safeInteger(item.position), index: item.index === null ? null : safeInteger(item.index, 0, 99999),
    })) };
  }
  if (Array.isArray(value.files)) {
    const files = value.files.map(file => ({ name: text(record(file).name), index: safeInteger(file.index) }));
    return { files, error };
  }
  const status = { error, player: text(value.player), active: value.active === null ? null : text(value.active) };
  if (value.reports !== undefined) status.reports = boolean(value.reports);
  return status;
}

export function scheduling(value) {
  record(value);
  const result = { automatic: boolean(value.automatic), mechanical: boolean(value.mechanical) };
  for (const key of ['tasks', 'httpTasks', 'ftpTasks', 'hlsTasks', 'btTasks', 'cloudTasks']) {
    result[key] = safeInteger(value[key], 1, 6);
  }
  for (const key of ['service', 'account', 'host', 'perTask']) {
    result[key] = safeInteger(value[key], 1, ['host', 'perTask'].includes(key) ? 48 : 60);
  }
  for (const key of ['downloadKib', 'uploadKib', 'writeKib']) {
    result[key] = safeInteger(value[key], 0, 1048576);
    if (result[key] && result[key] < 16) throw new BridgeError();
  }
  return result;
}

export function cloudPanel(value) {
  const { providers, loginUnavailable, accounts, copies, more } = record(value);
  if (![providers, loginUnavailable, accounts, copies].every(Array.isArray) || copies.length > 50) throw new BridgeError();
  function provider(name) {
    if (!['quark', 'uc', 'aliyun', 'xunlei'].includes(name)) throw new BridgeError();
    return name;
  }
  const services = providers.map(provider);
  const unavailable = loginUnavailable.map(provider);
  if (unavailable.some(name => !services.includes(name))) throw new BridgeError();
  function accountKey(key) {
    if (!/^[0-9a-f]{64}$/.test(text(key))) throw new BridgeError();
    return key;
  }
  // 只将管理所需的字段交给页面，拒绝未知状态和缺少归属的副本。
  const accountRows = accounts.map(row => {
    const { id, name, isDefault, expired, policy, pending } = record(row);
    if (pending !== null && !/^[A-Za-z0-9_-]{1,128}$/.test(text(pending))) throw new BridgeError();
    if (!['ask', 'submission', 'session', 'always', 'direct'].includes(policy)) throw new BridgeError();
    return { id: accountKey(id), provider: provider(row.provider), name: text(name), isDefault: boolean(isDefault), expired: boolean(expired), policy, pending };
  });
  const copyRows = copies.map(row => {
    const { id, account, directory, bytes, state, released, retained } = record(row);
    if (!/^[0-9a-f]{32}$/.test(text(id)) || !['review', 'login', 'consent', 'failed', 'checking', 'pending', 'paused', 'active'].includes(state)) throw new BridgeError();
    return { id, provider: provider(row.provider), account: accountKey(account), bytes: safeInteger(bytes), directory: text(directory), state, released: boolean(released), retained: boolean(retained) };
  });
  return { providers: services, loginUnavailable: unavailable, accounts: accountRows, copies: copyRows, more: boolean(more) };
}
/** 重下确认只在校验失败且宿主明确允许时显示。 */
export function renewResult(value, request) {
  actionResult(value);
  if (boolean(value.canRestart) && (!value.error || request.restart)) throw new BridgeError();
  return value;
}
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

/** 校验 BT 种子或磁力的文件清单预览，防止异常大数或缺失路径进入界面。 */
function btPreview(value) {
  const preview = { ...record(value) };
  text(preview.name); text(preview.infoHash);
  preview.trackersTruncated = preview.trackersTruncated === undefined ? false : boolean(preview.trackersTruncated);
  preview.total = safeInteger(preview.total);
  if (!Array.isArray(preview.files)) throw new BridgeError();
  preview.files = preview.files.map(item => {
    const file = { ...record(item) };
    text(file.path);
    return { index: safeInteger(file.index), path: file.path, size: safeInteger(file.size) };
  });
  return preview;
}

/** 选种子结果区分取消、业务错误与有效预览；成功时必须携带预览清单。 */
export function btChooseTorrentResult(value) {
  const result = { ...record(value) };
  boolean(result.cancelled); text(result.error);
  if (result.cancelled || result.error) return { cancelled: result.cancelled, error: result.error, preview: null };
  return { cancelled: false, error: '', preview: btPreview(result.preview) };
}

/** 预览结果成功必须附带文件清单，失败只传递固定中文文案。 */
export function btPreviewResult(value) {
  const result = { ...record(value) };
  text(result.error);
  if (result.error) return { error: result.error, preview: null };
  return { error: '', preview: btPreview(result.preview) };
}

/** BT 登记回执要求成功必有任务 ID、失败必无任务 ID；started 缺省视为未启动，notice 说明未自动启动原因。 */
export function btAddResult(value) {
  const result = { ...record(value) };
  text(result.id); text(result.error);
  if ((!result.error && !result.id) || (result.error && result.id)) throw new BridgeError();
  const started = result.started === undefined ? false : boolean(result.started);
  const notice = result.notice === undefined ? '' : text(result.notice);
  return { id: result.id, error: result.error, started, notice };
}

/** BT 任务行与常规 HTTP 任务独立校验，不污染 taskView 既有状态枚举。 */
function btRow(value) {
  const row = { ...record(value) };
  for (const key of ['id', 'state', 'name', 'infoHash', 'error']) text(row[key]);
  if (!row.id || !['paused', 'downloading', 'completed', 'failed', 'removing'].includes(row.state)) throw new BridgeError();
  boolean(row.seed);
  return {
    ...row,
    total: safeInteger(row.total),
    saved: safeInteger(row.saved),
    generation: safeInteger(row.generation),
    files: safeInteger(row.files),
    selectedFiles: safeInteger(row.selectedFiles),
  };
}

/** BT 任务列表保证任务 ID 唯一，全部数值通过安全整数校验。 */
export function btListResult(value) {
  record(value);
  if (!Array.isArray(value.rows)) throw new BridgeError();
  const rows = value.rows.map(btRow);
  if (new Set(rows.map(row => row.id)).size !== rows.length) throw new BridgeError();
  return { rows };
}

/** BT 控制回执返回固定错误文案及删除保留的未知文件数量。 */
export function btControlResult(value) {
  const result = { ...record(value) };
  text(result.error);
  const kept = result.kept === undefined ? 0 : safeInteger(result.kept);
  return { error: result.error, kept };
}

export function btReceiptResult(value) {
  const { files } = record(value);
  if (!Array.isArray(files) || files.length > 100) throw new BridgeError();
  const page = files.map(file => {
    record(file);
    return { index: safeInteger(file.index, 0, 99999), path: text(file.path), size: safeInteger(file.size), selected: boolean(file.selected) };
  });
  if (page.some((item, i) => !item.path || (i && page[i - 1].index + 1 !== item.index))) throw new BridgeError();
  return { files: page };
}

export function btTrackersResult(value) {
  const { labels, error } = record(value);
  if (!Array.isArray(labels) || labels.length > 128) throw new BridgeError();
  for (const label of labels) {
    if (!/^(?:https?|udp):\/\/[^/@?#\s]+$/.test(text(label))) throw new BridgeError();
  }
  return { labels, error: text(error) };
}

export function cloudFiles(value, request) {
  record(value);
  if (value.error) return { error: text(value.error) };
  const hash = id => {
    if (!/^[0-9a-f]{64}$/.test(text(id))) throw new BridgeError();
    return id;
  };
  if (request.action === 'bind') {
    if (value.state !== 'done') throw new BridgeError();
    return { state: value.state };
  }
  if (request.action === 'login') {
    if (value.state === 'done' || value.state === 'waiting') return { state: value.state };
    if (value.state !== 'scan' || !/^[a-f0-9]{32}$/.test(text(value.id))) throw new BridgeError();
    if (request.provider === 'aliyun') {
      const jpeg = text(value.jpeg);
      if (jpeg.length > 174764 || jpeg.length % 4 || !/^\/9j\/[A-Za-z0-9+/]*={0,2}$/.test(jpeg)) throw new BridgeError();
      return { state: value.state, id: value.id, jpeg };
    }
    if (!/^[01]{441,31329}$/.test(text(value.bits)) || !Number.isInteger(Math.sqrt(value.bits.length))) throw new BridgeError();
    return { state: value.state, id: value.id, bits: value.bits };
  }
  if (!Array.isArray(value.items)) throw new BridgeError();
  if (request.action === 'browse') {
    if (!/^[a-f0-9]{32}$/.test(text(value.group))) throw new BridgeError();
    const items = value.items.map(item => {
      if (!Array.isArray(record(item).path) || !item.path.length) throw new BridgeError();
      return { id: hash(item.id), folder: boolean(item.folder), path: item.path.map(text), bytes: safeInteger(item.bytes) };
    });
    return { group: value.group, items };
  }
  if (request.action !== 'submit' || value.items.length !== request.ids.length) throw new BridgeError();
  return { items: value.items.map((item, i) => {
    if (hash(record(item).item) !== request.ids[i] || (text(item.error) ? item.task !== null : !text(item.task))) throw new BridgeError();
    return { item: item.item, task: item.task, duplicate: boolean(item.duplicate), error: item.error };
  }) };
}
