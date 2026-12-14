import { matchesFilter, listSummary } from './list-model.js';

export const cloudNames = Object.freeze({ quark: '夸克网盘', uc: 'UC 网盘', aliyun: '阿里云盘', xunlei: '迅雷云盘' });
const cloudDomains = {
  quark: ['pan.quark.cn'], uc: ['drive.uc.cn'],
  aliyun: ['www.alipan.com', 'www.aliyundrive.com', 'alipan.com', 'aliyundrive.com'],
  xunlei: ['pan.xunlei.com'],
};

// detectInputSource 根据用户输入自动识别常规单条、常规批量或 BT 磁力链接。
export function detectInputSource(rawText) {
  const lines = String(rawText ?? '')
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(Boolean);
  if (!lines.length) {
    return { kind: 'empty', lines: [], magnet: '', hasMagnet: false, mixedMagnet: false };
  }
  const isMagnet = line => line.toLowerCase().startsWith('magnet:?');
  const magnetLines = lines.filter(isMagnet);
  if (lines.length === 1 && magnetLines.length === 1) {
    return { kind: 'magnet', lines, magnet: lines[0], hasMagnet: true, mixedMagnet: false };
  }
  if (magnetLines.length > 0) {
    return { kind: 'mixed-magnet', lines, magnet: magnetLines[0], hasMagnet: true, mixedMagnet: true };
  }
  for (const [kind, domains] of Object.entries(cloudDomains)) {
    if (domains.some(host => rawText.includes(`https://${host}/s/`))) {
      return { kind, lines, magnet: '', hasMagnet: false, mixedMagnet: false };
    }
  }
  if (lines.length === 1) {
    return { kind: 'single', lines, magnet: '', hasMagnet: false, mixedMagnet: false };
  }
  return { kind: 'batch', lines, magnet: '', hasMagnet: false, mixedMagnet: false };
}

// matchesBtFilter 将 BT 任务状态映射到主侧栏的统一分类口径。
export function matchesBtFilter(row, filter) {
  if (!row) return false;
  if (filter === '全部任务') return true;
  if (filter === '下载中') return row.state === 'downloading';
  if (filter === '已暂停') return row.state === 'paused';
  if (filter === '已完成') return row.state === 'completed';
  if (filter === '失败') return row.state === 'failed' || row.state === 'removing';
  return false;
}

// unifiedSummary 合并常规任务与 BT 任务计数，保持速度仅统计真实瞬时吞吐。
export function unifiedSummary(standardTasks = [], btRows = []) {
  const base = listSummary(standardTasks);
  const counts = { ...base.counts };
  const filters = ['全部任务', '下载中', '已暂停', '已完成', '失败'];
  for (const row of btRows) {
    for (const filter of filters) {
      if (matchesBtFilter(row, filter)) counts[filter]++;
    }
  }
  return {
    counts,
    speed: base.speed,
    standardTotal: standardTasks.length,
    btTotal: btRows.length,
  };
}

// filterUnifiedItems 返回统一列表项，支持状态分类、协议类型与关键词检索。
export function filterUnifiedItems({ standardTasks = [], btRows = [], filter = '全部任务', protocol = 'all', query = '' }) {
  const needle = String(query ?? '').trim().toLowerCase();
  const items = [];
  if (protocol === 'all' || protocol === 'standard') {
    for (const task of standardTasks) {
      if (!matchesFilter(task, filter)) continue;
      if (needle && !task.filename.toLowerCase().includes(needle)) continue;
      items.push({ kind: 'standard', uid: `std:${task.id}`, id: task.id, name: task.filename, task });
    }
  }
  if (protocol === 'all' || protocol === 'bt') {
    for (const row of btRows) {
      if (!matchesBtFilter(row, filter)) continue;
      if (needle && !row.name.toLowerCase().includes(needle) && !row.infoHash.toLowerCase().includes(needle)) continue;
      items.push({ kind: 'bt', uid: `bt:${row.id}`, id: row.id, name: row.name, bt: row });
    }
  }
  return items;
}

// fileCategory 按扩展名归类文件图标，不猜测后端未提供的来源协议。
export function fileCategory(filename = '') {
  const clean = String(filename).trim().toLowerCase();
  const dot = clean.lastIndexOf('.');
  if (dot <= 0 || dot === clean.length - 1) return 'file';
  const ext = clean.slice(dot + 1);
  if (['mp4', 'mkv', 'mov', 'avi', 'webm', 'flv', 'ts', 'm3u8'].includes(ext)) return 'video';
  if (['mp3', 'flac', 'wav', 'aac', 'ogg', 'm4a'].includes(ext)) return 'audio';
  if (['zip', 'rar', '7z', 'tar', 'gz', 'bz2', 'xz', 'zst'].includes(ext)) return 'archive';
  if (['iso', 'img', 'dmg', 'vhd', 'vhdx'].includes(ext)) return 'disk';
  if (['safetensors', 'gguf', 'onnx', 'pt', 'pth', 'bin', 'ckpt'].includes(ext)) return 'model';
  if (['exe', 'msi', 'deb', 'rpm', 'appimage', 'apk'].includes(ext)) return 'app';
  if (['png', 'jpg', 'jpeg', 'webp', 'gif', 'svg', 'bmp', 'avif'].includes(ext)) return 'image';
  if (['pdf', 'doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'txt', 'md', 'csv', 'json'].includes(ext)) return 'doc';
  return 'file';
}

// stateTone 返回统一状态视觉色调，供胶囊徽章与进度条共用。
export function stateTone(item) {
  if (item.kind === 'bt') {
    const state = item.bt?.state;
    if (state === 'downloading') return 'active';
    if (state === 'completed') return 'success';
    if (state === 'failed' || state === 'removing') return 'danger';
    return 'paused';
  }
  const task = item.task;
  if (!task) return 'paused';
  if (task.removing || task.operation === 'removeFailed' || task.operation === 'saveFailed' || task.state === 'failed') return 'danger';
  if (task.state === 'completed') return 'success';
  if (task.state === 'downloading' && task.retry?.waiting > 0) return 'warning';
  if (['queued', 'downloading', 'finalizing'].includes(task.state)) return 'active';
  return 'paused';
}
