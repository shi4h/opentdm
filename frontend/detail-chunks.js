import { bytes } from './format.js';

const stateNames = { waiting: '待传输', waitingResource: '等待资源', transferring: '传输中', retrying: '等待重试', complete: '已下载', paused: '已暂停', stopping: '停止并保存中', checking: '校验中', failed: '失败', stopped: '已停止' };
const entries = [];
let taskID;

// clearChunks 释放上一任务的节点引用；任务切换时不保留旧字节区间或旧滚动位置。
export function clearChunks() {
  // 节点只由本模块创建；空详情的每次查询不应再次清空节点、设置 hidden 或重建相同提示文字。
  if (taskID === undefined && entries.length === 0) return;
  taskID = undefined;
  entries.length = 0;
  document.querySelector('#chunk-map').replaceChildren();
  document.querySelector('#chunk-rows').replaceChildren();
  document.querySelector('#chunk-table-area').scrollTop = 0;
  document.querySelector('#chunk-table-area').hidden = true;
  document.querySelector('#chunk-map').hidden = true;
  document.querySelector('#chunk-summary').textContent = '选择任务后显示实际分块';
}

// createChunk 按文件字节占比分配条宽；分块数量由引擎给出，不强行画成 32 个等宽槽。
function createChunk(chunk, index, size) {
  const segment = document.createElement('span');
  segment.className = 'chunk-segment';
  segment.style.flex = `${chunk.end - chunk.start + 1} 1 0%`;
  const fill = document.createElement('span');
  fill.className = 'chunk-fill';
  segment.append(fill);
  // 区间从零开始且包含末字节；表格提供完整数字，图形无需用颜色承担全部语义。
  const row = document.createElement('tr');
  for (const text of [String(index + 1), `${chunk.start.toLocaleString('zh-CN')}–${chunk.end.toLocaleString('zh-CN')}`, '', bytes(size), '']) {
    const cell = document.createElement('td');
    cell.textContent = text;
    row.append(cell);
  }
  document.querySelector('#chunk-map').append(segment);
  document.querySelector('#chunk-rows').append(row);
  return { segment, fill, row };
}

// renderChunks 复用当前任务的有限节点，仅改动实际变化的状态和进度，保持滚动和键盘焦点。
export function renderChunks(task) {
  if (taskID !== task.id || entries.length !== task.chunks.length) {
    clearChunks();
    taskID = task.id;
    for (const [index, chunk] of task.chunks.entries()) entries.push(createChunk(chunk, index, chunk.end - chunk.start + 1));
  }
  let complete = 0;
  let transferring = 0;
  let retrying = 0;
  let waitingResources = 0;
  // 填充只表示各块已落盘前缀；同一位置未下载的后缀保持空白，不把总百分比摊给所有块。
  for (const [index, chunk] of task.chunks.entries()) {
    const entry = entries[index];
    const percent = chunk.downloaded / (chunk.end - chunk.start + 1) * 100;
    const state = chunk.state === 'waitingResource' && chunk.resourceWait ? `等待${chunk.resourceWait}` : stateNames[chunk.state] ?? '未知';
    const width = `${percent}%`;
    if (entry.fill.style.width !== width) entry.fill.style.width = width;
    if (entry.segment.dataset.state !== chunk.state) entry.segment.dataset.state = chunk.state;
    // 数字与状态文字对应相同快照；错误块不会因为条形达到 100% 就被标为成功。
    const downloaded = bytes(chunk.downloaded);
    if (entry.row.cells[2].textContent !== downloaded) entry.row.cells[2].textContent = downloaded;
    if (entry.row.cells[4].textContent !== state) entry.row.cells[4].textContent = state;
    if (chunk.complete) complete++;
    if (chunk.state === 'transferring') transferring++;
    if (chunk.state === 'retrying') retrying++;
    if (chunk.state === 'waitingResource') waitingResources++;
  }
  document.querySelector('#chunk-map').hidden = false;
  document.querySelector('#chunk-table-area').hidden = false;
  const summary = `${task.chunks.length} 个分块 · ${complete} 块已下载 · ${transferring} 块传输中 · ${retrying} 块等待重试 · ${waitingResources} 块等待资源`;
  const label = document.querySelector('#chunk-summary');
  if (label.textContent !== summary) label.textContent = summary;
}
