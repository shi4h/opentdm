import * as contracts from './contracts.js';
import { createSubscription } from './lifecycle.js';

// 只导出语义门面，页面不能拼接任意命令名或取得原始平台适配器。
export const serviceCommands = Object.freeze({
  addDownload: 'add_download', addDownloads: 'add_downloads', controlTasks: 'control_tasks',
  readHfCredentialStatus: 'read_hf_credential_status', saveHfToken: 'save_hf_token', clearHfToken: 'clear_hf_token',
  playback: 'playback',
  scheduling: 'scheduling',
  setTaskConnections: 'set_task_connections', readTaskList: 'read_task_list', setListVisibility: 'set_list_visibility',
  renewTaskSource: 'renew_task_source',
  cloudPanel: 'cloud_panel', cloudAction: 'cloud_action', cloudFiles: 'cloud_files',
  pauseTask: 'pause_task', resumeTask: 'resume_task', retryTask: 'retry_task', copyTaskDiagnostic: 'copy_task_diagnostic',
  revealCompletedFile: 'reveal_completed_file', chooseDownloadDirectory: 'choose_download_directory',
  openTaskDetails: 'open_task_details', selectTaskDetails: 'select_task_details', readCurrentDetails: 'read_current_details',
});

// BT 命令与常规下载服务分开登记，避免把 BT 状态并入严格校验的 read_task_list。
export const btCommands = Object.freeze({
  btChooseTorrent: 'bt_choose_torrent', btPreview: 'bt_preview', btAdd: 'bt_add',
  btList: 'bt_list', btControl: 'bt_control', btReceipt: 'bt_receipt', btTrackers: 'bt_trackers',
});

/** 只认可宿主固定错误码；任意字符串错误可能含敏感参数，统一保留结果未知。 */
function bridgeFailure(error) {
  const messages = { NOT_READY: '下载与任务服务尚未接入。', WINDOW_ERROR: '窗口操作失败，请重试。', REVISION_LIMIT: '窗口版本超出安全范围，请重启应用。' };
  if (error && messages[error.code]) return new contracts.BridgeError(messages[error.code], error.code);
  return new contracts.BridgeError('未能确认桌面调用结果，请核对状态后使用原请求重试。');
}

/** 通过可注入的传输适配器建立固定门面；替身仅用于测试，产品使用真实 Tauri。 */
export function createDesktopBridge(adapter) {
  /** 冻结本次请求用于回执关联；通信失败保持拒绝，不伪造明确业务错误回执。 */
  async function invoke(command, request, validate, hasRequest = true) {
    const captured = hasRequest ? contracts.safeWire(structuredClone(request)) : undefined;
    let result;
    try { result = await adapter.invoke(command, hasRequest ? { request: captured } : {}); }
    catch (error) { throw bridgeFailure(error); }
    return validate(contracts.safeWire(result), captured);
  }
  /** 订阅只解包 payload；格式错误报告协议问题，不把 Tauri 或 Wails 外壳交给页面。 */
  function listen(name, validate, callback, onError = () => {}) {
    return createSubscription(handler => adapter.listen(name, event => handler(event.payload)), payload => {
      try { callback(validate(contracts.safeWire(payload))); }
      catch (error) { onError(error instanceof contracts.BridgeError ? error : new contracts.BridgeError()); }
    });
  }
  return Object.freeze({
    // 新增与控制均采用单 request 对象；验证器保存本次目标，不依赖后续页面选择。
    addDownload: request => invoke(serviceCommands.addDownload, request, contracts.addResult),
    addDownloads: request => invoke(serviceCommands.addDownloads, request, contracts.batchAddResult),
    controlTasks: request => invoke(serviceCommands.controlTasks, request, contracts.controlResult),
    // 凭据仅单次传参，结果中不回显明文；无参能力不传空伪请求对象。
    readHfCredentialStatus: () => invoke(serviceCommands.readHfCredentialStatus, undefined, contracts.credentialStatus, false),
    saveHfToken: request => invoke(serviceCommands.saveHfToken, request, contracts.actionResult),
    clearHfToken: () => invoke(serviceCommands.clearHfToken, undefined, contracts.actionResult, false),
    // 并发与单项控制只确认应用结果，不在桥接层自行修改任务状态。
    playback: request => invoke(serviceCommands.playback, request, contracts.playback),
    scheduling: request => invoke(serviceCommands.scheduling, request, contracts.scheduling),
    setTaskConnections: request => invoke(serviceCommands.setTaskConnections, request, contracts.actionResult),
    renewTaskSource: request => invoke(serviceCommands.renewTaskSource, request, contracts.renewResult),
    cloudPanel: request => invoke(serviceCommands.cloudPanel, request, contracts.cloudPanel),
    cloudFiles: request => invoke(serviceCommands.cloudFiles, request, contracts.cloudFiles),
    cloudAction: request => invoke(serviceCommands.cloudAction, request, contracts.actionResult),
    pauseTask: request => invoke(serviceCommands.pauseTask, request, contracts.actionResult),
    resumeTask: request => invoke(serviceCommands.resumeTask, request, contracts.actionResult),
    retryTask: request => invoke(serviceCommands.retryTask, request, contracts.actionResult),
    // 系统能力仅接受任务 ID 或当前目录，不开放通用 Shell 和文件访问。
    copyTaskDiagnostic: request => invoke(serviceCommands.copyTaskDiagnostic, request, contracts.actionResult),
    revealCompletedFile: request => invoke(serviceCommands.revealCompletedFile, request, contracts.actionResult),
    chooseDownloadDirectory: request => invoke(serviceCommands.chooseDownloadDirectory, request, contracts.stringResult),
    // 列表与详情保留独立版本序列；关闭只经各窗口自身的宿主命令。
    readTaskList: () => invoke(serviceCommands.readTaskList, undefined, contracts.listSnapshot, false),
    setListVisibility: request => invoke(serviceCommands.setListVisibility, request, contracts.voidResult),
    openTaskDetails: request => invoke(serviceCommands.openTaskDetails, request, contracts.voidResult),
    selectTaskDetails: request => invoke(serviceCommands.selectTaskDetails, request, contracts.voidResult),
    readCurrentDetails: () => invoke(serviceCommands.readCurrentDetails, undefined, contracts.currentDetails, false),
    // 启动只读能力与关闭是 V2 桌面生命周期扩展，不冒充 V1 原有服务。
    readBootstrapStatus: () => invoke('read_bootstrap_status', undefined, contracts.bootstrapStatus, false),
    closeDetails: () => invoke('close_details', undefined, contracts.voidResult, false),
    requestAppClose: () => invoke('request_app_close', undefined, contracts.voidResult, false),
    // BT 能力使用独立命令与契约校验；种子字节仅在后端暂存，页面不接触原始文件数据。
    btChooseTorrent: () => invoke(btCommands.btChooseTorrent, undefined, contracts.btChooseTorrentResult, false),
    btPreview: request => invoke(btCommands.btPreview, request, contracts.btPreviewResult),
    btAdd: request => invoke(btCommands.btAdd, request, contracts.btAddResult),
    btList: () => invoke(btCommands.btList, undefined, contracts.btListResult, false),
    btControl: request => invoke(btCommands.btControl, request, contracts.btControlResult),
    btReceipt: request => invoke(btCommands.btReceipt, request, contracts.btReceiptResult),
    btTrackers: request => invoke(btCommands.btTrackers, request, contracts.btTrackersResult),
    // 事件只能订阅本窗口；页面没有发送任意应用事件的门面。
    onListSnapshot: (callback, onError) => listen('downloads:snapshot', contracts.listSnapshot, callback, onError),
    onListInvalidated: (callback, onError) => listen('downloads:changed', contracts.voidResult, callback, onError),
    onBtChanged: (callback, onError) => listen('bt:changed', contracts.voidResult, callback, onError),
    onShutdownStarted: (callback, onError) => listen('downloads:shutdown', value => value === 'saveFailed' ? value : contracts.voidResult(value), callback, onError),
    onDetailSelection: (callback, onError) => listen('details:selected', contracts.selection, callback, onError),
    onDetailsClosing: (callback, onError) => listen('details:closing', contracts.voidResult, callback, onError),
  });
}

// 平台 SDK 只在此处出现，模块导入时不读取窗口，纯契约测试无需启动浏览器。
export const desktop = createDesktopBridge({
  invoke: (command, args) => globalThis.__TAURI__.core.invoke(command, args),
  listen: (name, callback) => globalThis.__TAURI__.window.getCurrentWindow().listen(name, callback),
});
