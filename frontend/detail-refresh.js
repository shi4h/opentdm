// createDetailRefresh 将窗口生命周期与异步读取封装在一个计时链中，便于验证迟到响应和关闭竞态。
export function createDetailRefresh(options) {
  const schedule = options.schedule ?? setTimeout;
  const cancel = options.cancel ?? clearTimeout;
  let revision = -1;
  let timer;
  let busy = false;
  let again = false;
  let disposed = false;

  // refresh 只接收不早于当前选择的快照；旧请求完成后也不能创建第二条轮询链。
  async function refresh() {
    if (disposed) return;
    if (busy) { again = true; return; }
    busy = true;
    cancel(timer);
    const requestedRevision = revision;
    try {
      const snapshot = await options.read();
      // 关闭、切换任务或 A→B→A 后，迟到结果只能被丢弃，不能恢复旧内容。
      if (!disposed && snapshot.revision >= revision) {
        revision = snapshot.revision;
        options.render(snapshot.task);
      }
    } catch {
      if (!disposed && requestedRevision === revision) options.onError();
    } finally {
      busy = false;
      // 空态由选择事件唤醒；当前没有任务服务时也不能永久轮询占用资源。
      if (!disposed && (again || (options.shouldPoll?.() ?? true))) timer = schedule(refresh, again ? 0 : options.delay());
      again = false;
    }
  }

  // select 先清空旧任务再取新数据，慢请求期间显示加载态，而非错误任务的可操作按钮。
  function select(selection) {
    if (disposed || selection.revision <= revision) return;
    revision = selection.revision;
    options.render(null);
    refresh();
  }

  // dispose 必须在窗口关闭时调用；在途请求允许结束，但不能再渲染或安排计时器。
  function dispose() {
    disposed = true;
    cancel(timer);
  }

  return { refresh, select, dispose, revision: () => revision };
}
