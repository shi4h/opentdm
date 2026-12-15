import { bytes } from './format.js';

import { cloudNames as services } from './unified-model.js';
const policies = { ask: '每次询问', session: '本次会话允许', always: '始终允许', direct: '仅免转存' };
const states = {
  review: '待核对，请到网盘确认副本并手动处理', login: '等待原账号登录',
  consent: '等待原账号重新授权', failed: '网盘操作失败，稍后自动重试', checking: '正在核对转存结果',
  pending: '等待清理', paused: '已保留，供任务续传', active: '下载使用中',
};

function node(tag, text, className = '') {
  const el = document.createElement(tag);
  el.className = className;
  el.textContent = text;
  return el;
}

export function installCloudPanel(desktop, closing) {
  const get = id => document.getElementById(`cloud-${id}`);
  const dialog = get('dialog');
  let page = 0;
  let busy = false;
  let confirmation;
  let scan = 0;
  let scanTimer = null;

  function stopScan() {
    scan++;
    if (scanTimer !== null) {
      clearTimeout(scanTimer);
      scanTimer = null;
    }
    get('scan').hidden = true;
    get('qr').width = 0;
    get('qr-image').removeAttribute('src');
  }

  function showScan(result) {
    const canvas = get('qr');
    const image = get('qr-image');
    canvas.hidden = Boolean(result.jpeg);
    image.hidden = !result.jpeg;
    if (result.jpeg) {
      image.src = `data:image/jpeg;base64,${result.jpeg}`;
      get('scan-note').textContent = '用阿里云盘 App 或微信扫码并确认授权';
    } else {
      const width = Math.sqrt(result.bits.length);
      const scale = Math.max(2, Math.floor(256 / (width + 8)));
      canvas.width = canvas.height = (width + 8) * scale;
      const ctx = canvas.getContext('2d');
      ctx.fillStyle = 'white';
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.fillStyle = 'black';
      for (let i = 0; i < result.bits.length; i++) {
        if (result.bits[i] === '1') ctx.fillRect((4 + i % width) * scale, (4 + Math.floor(i / width)) * scale, scale, scale);
      }
      get('scan-note').textContent = '用夸克 App 扫码并确认登录';
    }
    get('scan').hidden = false;
  }

  function setBusy(value) {
    busy = value;
    dialog.setAttribute('aria-busy', String(value));
    for (const control of dialog.querySelectorAll('button, select')) control.disabled = value;
  }

  async function login(provider) {
    const web = ['uc', 'xunlei'].includes(provider);
    stopScan();
    const generation = scan;
    let challenge = null;
    get('error').textContent = web ? `请在${services[provider]}官方网页完成登录。` : '正在获取二维码…';
    try {
      while (dialog.open && generation === scan && !closing()) {
        if (web) setBusy(true);
        let result;
        try {
          result = await desktop.cloudFiles({ action: 'login', provider, challenge });
        } finally {
          if (web) setBusy(false);
        }
        if (generation !== scan || !dialog.open) return;
        if (result.error) { stopScan(); get('error').textContent = result.error; return; }
        if (result.state === 'done') { stopScan(); await load(); return; }
        if (result.state === 'scan') {
          challenge = result.id;
          showScan(result);
          get('error').textContent = '';
        }
        await new Promise(resolve => {
          scanTimer = setTimeout(() => { scanTimer = null; resolve(); }, 2000);
        });
      }
    } catch {
      if (generation === scan) { stopScan(); get('error').textContent = '登录状态未确认，请刷新账号列表。'; }
    }
  }

  function confirm(request, message) {
    if (request) stopScan();
    confirmation = request;
    get('prompt').textContent = message || '';
    get('confirm').hidden = !request;
    get('actions').hidden = Boolean(request);
    for (const section of dialog.querySelectorAll('section')) section.inert = Boolean(request);
    if (request) get('cancel').focus();
  }

  function action(label, request, prompt) {
    const button = node('button', label, 'compact-btn');
    button.type = 'button';
    button.addEventListener('click', () => prompt ? confirm(request, prompt) : load(request));
    return button;
  }

  function accountItem(account) {
    const { provider, id, name, expired, isDefault, policy } = account;
    const item = node('div', '', 'cloud-item');
    const title = `${services[provider]} · ${name} (${id.slice(0, 8)})`;
    item.append(node('strong', title + (isDefault ? ' · 默认' : '') + (expired ? ' · 需重新登录' : '')));
    const controls = node('div', '', 'cloud-controls');
    if (account.pending && !expired) {
      const submission = account.pending;
      controls.append(action('仅允许本次提交', { action: 'once', id, submission },
        `仅允许 ${title} 为提交 ${submission} 创建临时副本？确认后请继续对应的任务。`));
    }
    const select = document.createElement('select');
    select.setAttribute('aria-label', `${title} 转存授权`);
    if (policy === 'submission') select.add(new Option('仅本次提交', 'submission'));
    for (const [key, value] of Object.entries(policies)) select.add(new Option(value, key));
    select.value = policy;
    select.addEventListener('change', () => {
      const next = select.value;
      select.value = policy;
      const request = { action: 'policy', id, policy: next };
      if (['session', 'always'].includes(next)) {
        confirm(request, `允许 OpenTDM 在 ${title} 的专用目录创建临时转存副本？授权范围为“${policies[next]}”。`);
      } else load(request);
    });
    controls.append(node('span', '转存授权'), select);
    if (policy !== 'ask') controls.append(action('撤销授权', { action: 'policy', id, policy: 'ask' }));
    if (!isDefault) controls.append(action('设为默认', { action: 'default', id }));
    controls.append(action('移除', { action: 'remove', id }, `移除 ${title} 的本机凭据和转存授权？任务与断点会保留，临时副本将等待原账号重新授权。`));
    item.append(controls);
    return item;
  }

  function copyItem(copy) {
    const { id, provider, account, state, released, retained } = copy;
    const item = node('div', '', 'cloud-item');
    item.append(node('strong', `${services[provider]} · ${account.slice(0, 8)} · ${bytes(copy.bytes)}`),
      node('p', `${copy.directory} · ${id.slice(0, 8)}`, 'section-note'), node('p', states[state], 'section-note'));
    const controls = node('div', '', 'cloud-controls');
    if (retained) item.append(node('p', '已选择在任务结束后保留此副本。', 'section-note'));
    if (state === 'consent') controls.append(action('重新授权', { action: 'reauthorize', id }, retained ? '允许原账号核对此副本并继续下载？' : '允许原账号继续核对此副本？临时副本需要手动清理。'));
    if (['failed', 'pending', 'checking'].includes(state)) controls.append(action('重试', { action: 'retry', id }));
    if (!retained && (released || ['review', 'active', 'paused'].includes(state))) {
      controls.append(action('保留副本', { action: 'keep', id }, '保留云端文件并结束此副本的自动清理？后续可在网盘中手动管理。'));
    }
    item.append(controls);
    return item;
  }

  function render({ providers, loginUnavailable, accounts, copies, more }) {
    const available = providers.filter(provider => !loginUnavailable.includes(provider));
    get('logins').replaceChildren(...available.map(provider => action(`登录${services[provider]}`, { action: 'login', provider })));
    get('accounts').replaceChildren(...accounts.map(accountItem));
    if (!accounts.length && available.length) get('accounts').append(node('p', '登录后可为每个账号设置转存授权。', 'section-note'));
    if (!providers.length) get('logins').append(node('p', '当前版本暂未接入网盘登录。', 'section-note'));
    for (const provider of loginUnavailable) get('logins').append(node('span', `${services[provider]}登录暂未开放`, 'section-note'));
    get('copies').replaceChildren(...copies.map(copyItem));
    if (!copies.length) get('copies').append(node('p', '暂无临时副本', 'status-callout'));
    get('prev').hidden = page === 0;
    get('next').hidden = !more;
  }

  async function load(request, target = page) {
    if (busy || closing()) return;
    if (request?.action === 'login') return login(request.provider);
    stopScan();
    setBusy(true);
    confirm();
    get('error').textContent = '';
    try {
      if (request) get('error').textContent = (await desktop.cloudAction(request)).error;
      let data = await desktop.cloudPanel({ page: target });
      if (!data.copies.length && target > 0) {
        target = 0;
        data = await desktop.cloudPanel({ page: 0 });
      }
      page = target;
      render(data);
    } catch {
      get('accounts').replaceChildren();
      get('copies').replaceChildren();
      get('logins').replaceChildren();
      get('error').textContent = '网盘状态尚未确认，请刷新后核对。';
    } finally {
      setBusy(false);
    }
  }

  get('cancel').addEventListener('click', () => confirm());
  get('accept').addEventListener('click', () => load(confirmation));
  get('prev').addEventListener('click', () => load(null, page - 1));
  get('next').addEventListener('click', () => load(null, page + 1));
  get('refresh').addEventListener('click', () => load());
  for (const id of ['close', 'done']) get(id).addEventListener('click', () => { if (!busy) dialog.close(); });
  dialog.addEventListener('cancel', event => {
    if (busy || confirmation) event.preventDefault();
    if (confirmation) confirm();
  });
  dialog.addEventListener('close', () => { stopScan(); confirm(); });
  return () => {
    if (closing() || busy) return;
    dialog.showModal();
    load(null, 0);
  };
}
