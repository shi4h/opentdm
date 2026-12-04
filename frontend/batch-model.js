const byteLength = value => new TextEncoder().encode(value).length;

// createBatchDraft 保留原行号和稳定条目身份；空行不变成任务，失败修正仍使用原键。
export function createBatchDraft({ text, directory, connections, makeID = () => crypto.randomUUID() }) {
  const lines = text.split(/\r\n|\n|\r/).map((url, index) => ({ url: url.trim(), line: index + 1 })).filter(item => item.url);
  if (!lines.length || lines.length > 100) throw new Error('请输入 1～100 条链接，每行一个，空行会忽略。');
  if (byteLength(text) + byteLength(directory) > 256 * 1024) throw new Error('批量输入总长度不能超过 256 KiB。');
  const batchID = makeID();
  const items = lines.map(item => ({ key: makeID(), line: item.line, options: { url: item.url }, result: null }));

  // request 只重发尚未接收的条目；未知结果由提交闸门保存原请求，不能在这里猜测已接收项。
  function request() {
    return { batchID, directory, connections, items: items.filter(item => !item.result?.id).map(item => ({ key: item.key, ...item.options })) };
  }

  // correct 允许未接收条目改变内容，并将覆盖值带回重试；已接收项不可被修正操作重用。
  function correct(key, options) {
    const item = items.find(item => item.key === key);
    if (!item || item.result?.id) throw new Error('该条目已经接收或不在当前批次中。');
    item.options = { ...options };
    return { batchID, directory, connections, items: [{ key, ...item.options }] };
  }

  // apply 按键关联乱序或子集回执，不能靠结果数组序号把修正写到另一行。
  function apply(response) {
    for (const result of response.items || []) {
      const item = items.find(item => item.key === result.key);
      if (item && !item.result?.id) item.result = { ...result };
    }
  }

  // rows 只导出显示事实，不把原始 URL 或凭据放进结果表渲染模型。
  function rows() { return items.map(item => ({ key: item.key, line: item.line, ...item.result })); }
  // item 仅在用户选择修正时读取输入副本，共同目录和并发作为缺省值补齐。
  function item(key) {
    const entry = items.find(item => item.key === key);
    return entry ? { directory, connections, ...entry.options, key: entry.key, line: entry.line } : null;
  }
  // defaults 只影响未接收且未单独覆盖的条目，成功项不重发，因此不会改变其已创建目标。
  function defaults(next) { directory = next.directory; connections = next.connections; }
  return { batchID, get directory() { return directory; }, get connections() { return connections; }, request, correct, apply, rows, item, defaults };
}
