/** 异步监听返回前也能销毁；迟到注册立即注销，回调永远受 disposed 保护。 */
export function createSubscription(register, callback) {
  let disposed = false;
  let unlisten;
  const ready = Promise.resolve().then(() => register(payload => { if (!disposed) callback(payload); })).then(stop => {
    if (typeof stop !== 'function') throw new Error('桌面监听未返回注销能力');
    if (disposed) stop();
    else unlisten = stop;
  });
  // 即使调用方尚未聚合 ready，也不产生无处理拒绝；原 Promise 仍向调用方报告失败。
  ready.catch(() => {});
  return { ready, dispose() {
    if (disposed) return;
    disposed = true;
    const stop = unlisten;
    unlisten = undefined;
    stop?.();
  } };
}

/** 先等待全部必要监听，再读取最新状态；失败或页面销毁会释放整组监听。 */
export function createWindowLifecycle({ subscriptions, readInitial, onError }) {
  let disposed = false;
  // 无论某个注销是否失败，都继续释放其他监听，不能留下窗口级订阅泄漏。
  function dispose() {
    if (disposed) return;
    disposed = true;
    for (const subscription of subscriptions) { try { subscription.dispose(); } catch { /* 宿主销毁仍负责最终资源释放。 */ } }
  }
  const ready = Promise.all(subscriptions.map(item => item.ready)).then(() => {
    if (!disposed) return readInitial();
  }).catch(error => {
    if (disposed) return;
    dispose();
    onError(error);
  });
  return { ready, dispose };
}
