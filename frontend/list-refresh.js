// createListRefresh 合并手动读取与带版本推送；不为下载进度建立永久绑定轮询。
export function createListRefresh({ read, render, onError, schedule = setTimeout, cancel = clearTimeout }) {
  let revision = 0;
  let disposed = false;
  let reading = false;
  let again = false;
  let retry;

  // accept 使用后端递增版本丢弃乱序结果；成功推送也解除读取失败后的重试计时。
  function accept(message) {
    if (disposed || !message || message.revision <= revision) return;
    revision = message.revision;
    cancel(retry);
    retry = undefined;
    render(message.view);
  }

  // refresh 只用于启动、用户操作与故障恢复；在途期间的密集唤醒最多合并为一次追加读取。
  async function refresh() {
    if (disposed) return;
    if (reading) { again = true; return; }
    reading = true;
    cancel(retry);
    retry = undefined;
    const startedAt = revision;
    try { accept(await read()); }
    catch (error) {
      // 请求失败时若已有更新的真实推送，则界面已经恢复，不覆盖为过期的连接错误。
      if (!disposed && revision === startedAt) {
        onError(error);
        // 未接入是确定能力边界，不是网络故障；不启动永远成功不了的重连轮询。
        if (error?.code !== 'NOT_READY') retry = schedule(refresh, 2000);
      }
    } finally {
      reading = false;
      if (!disposed && again) {
        again = false;
        cancel(retry);
        retry = schedule(refresh, 0);
      }
    }
  }

  // dispose 使原生窗口销毁后的迟到请求失效，并清除唯一的恢复计时器。
  function dispose() {
    disposed = true;
    again = false;
    cancel(retry);
    retry = undefined;
  }
  return { accept, refresh, dispose };
}
