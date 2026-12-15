import { bytes, remaining } from './format.js';
import { cloudNames, fileCategory } from './unified-model.js';
import { applicable } from './control-model.js';

export function searchableFiles(rows, search, type) {
  const query = search.trim().toLowerCase();
  return rows.filter(item => item.path.join('/').toLowerCase().includes(query)
    && (!type || (!item.folder && fileCategory(item.path.at(-1)) === type)));
}

export function availableAccounts(accounts, provider) {
  return accounts.filter(item => item.provider === provider && !item.expired);
}

export function installDrive(desktop, manage) {
  const get = id => document.getElementById(`drive-${id}`);
  const dialog = get('dialog');
  const provider = get('provider');
  for (const [id, name] of Object.entries(cloudNames)) provider.add(new Option(name, id));
  let options, group, busy, retry, folders, rows, selected, errors;
  let unconfirmed = null;
  const status = message => { get('status').textContent = message; };
  let accountRequest = 0;
  let openEpoch = 0;
  let manageListener = null;
  const visible = () => searchableFiles(rows, get('search').value, get('type').value);

  function clearManageListener() {
    if (!manageListener) return;
    document.getElementById('cloud-dialog')?.removeEventListener('close', manageListener);
    manageListener = null;
  }

  function controls() {
    const locked = busy || retry || Boolean(unconfirmed);
    for (const id of ['provider', 'account', 'code', 'load', 'strategy']) get(id).disabled = locked;
    get('manage').disabled = busy;
    get('browser').inert = busy || Boolean(unconfirmed);
    get('close').disabled = busy;
    get('back').disabled = locked || !folders.length;
    get('load').disabled ||= !get('account').value;
    get('tree').disabled = locked || !group;
    get('submit').textContent = options.task ? '核对并切换账号' : unconfirmed ? '核对原提交' : retry ? '重试未接收项' : '开始下载';
    const files = [...selected.values()].filter(item => !item.folder);
    get('submit').disabled = busy || !get('account').value || (!options.task && (!files.length || files.length > 10000));
    for (const id of ['all', 'invert']) get(id).disabled = locked;
    const size = files.reduce((sum, file) => sum + file.bytes, 0);
    get('size').textContent = `已选 ${files.length} 项 · ${bytes(size)}`;
  }

  function render() {
    const items = visible();
    const list = get('rows');
    list.replaceChildren();
    for (const file of items) {
      const row = document.createElement(file.folder ? 'div' : 'label');
      if (file.folder) row.className = 'drive-folder-row';
      const check = document.createElement('input');
      check.type = 'checkbox';
      check.checked = selected.has(file.id);
      check.disabled = retry || Boolean(unconfirmed);
      check.addEventListener('change', () => {
        if (file.folder) return load(file.id, true, check.checked);
        if (check.checked) selected.set(file.id, file);
        else selected.delete(file.id);
        controls();
      });
      const name = document.createElement(file.folder ? 'button' : 'span');
      name.textContent = file.path.join('/') + (file.folder ? '/' : '');
      if (file.folder) {
        name.type = 'button';
        name.disabled = retry || Boolean(unconfirmed);
        name.className = 'link-btn';
        name.onclick = () => load(file.id);
        check.setAttribute('aria-label', `递归选择 ${name.textContent}`);
      }
      const size = document.createElement('small');
      size.textContent = errors.get(file.id) || (file.folder ? '文件夹' : bytes(file.bytes));
      row.append(check, name, size);
      list.append(row);
    }
    if (!items.length) list.textContent = group ? '没有匹配的文件' : '选择账号后读取目录';
    controls();
  }

  async function run(request, update) {
    if (busy) return;
    const epoch = openEpoch;
    busy = true;
    controls();
    try {
      const response = await desktop.cloudFiles(request);
      if (epoch !== openEpoch || !dialog.open) return;
      if (response.error) status(response.error);
      else update(response);
    } catch {
      if (epoch === openEpoch && dialog.open) {
        // 通信中断或回执校验失败时，服务端可能已经接收部分条目。
        if (request.action === 'submit') unconfirmed = request;
        status('未能确认操作结果，请使用原请求重试。');
      }
    } finally {
      busy = false;
      if (epoch === openEpoch && dialog.open) render();
    }
  }

  function reset() {
    group = null;
    folders = [];
    selected = new Map();
    errors = new Map();
    rows = [];
    retry = false;
    unconfirmed = null;
    get('search').value = get('type').value = '';
    status('');
    render();
  }

  function load(folder = null, recursive = false, select, back = false) {
    if (unconfirmed || busy || retry) return;
    if (folder === null) reset();
    status('正在读取文件…');
    return run({ action: 'browse', account: get('account').value, text: options.text || '', code: get('code').value, folder, recursive }, response => {
      group = response.group;
      if (select !== undefined) {
        for (const item of response.items) {
          if (item.folder) continue;
          if (select) selected.set(item.id, item);
          else selected.delete(item.id);
        }
        const directory = rows.find(row => row.id === folder);
        if (select) selected.set(folder, directory);
        else selected.delete(folder);
      } else {
        if (back) folders.pop();
        else if (folder && !recursive) folders.push(folder);
        rows = response.items;
      }
      status('');
      get('rows').scrollTop = 0;
    });
  }

  async function accounts() {
    const request = ++accountRequest;
    const select = get('account');
    select.replaceChildren();
    reset();
    try {
      const service = provider.value;
      const data = await desktop.cloudPanel({ page: 0 });
      if (request !== accountRequest || !dialog.open) return;
      for (const account of availableAccounts(data.accounts, service)) {
        select.add(new Option(`${account.name} · ${account.id.slice(0, 8)}`, account.id, false, account.isDefault));
      }
      if (select.value) {
        if (!options.task) await load();
      } else if (data.loginUnavailable.includes(service)) {
        status(`${cloudNames[service]}登录暂未开放。`);
      } else {
        status(`请先在“管理账号”中登录${cloudNames[service]}。`);
      }
    } catch {
      if (request !== accountRequest || !dialog.open) return;
      status('读取网盘账号失败。');
    }
    controls();
  }
  provider.onchange = accounts;
  get('account').onchange = () => options.task ? controls() : load();
  get('manage').onclick = () => {
    clearManageListener();
    const cloudDialog = document.getElementById('cloud-dialog');
    manage();
    if (cloudDialog?.open) {
      manageListener = () => {
        clearManageListener();
        if (dialog.open && !unconfirmed && !retry) accounts();
      };
      cloudDialog.addEventListener('close', manageListener, { once: true });
    }
  };
  get('load').onclick = () => load();
  get('tree').onclick = () => load(folders.at(-1) || '', true);
  get('back').onclick = () => load(folders.at(-2) || '', false, undefined, true);
  get('search').oninput = render;
  get('type').onchange = render;
  for (const action of ['all', 'invert']) get(action).onclick = () => {
    for (const file of visible()) {
      if (file.folder) continue;
      if (action === 'invert' && selected.has(file.id)) selected.delete(file.id);
      else selected.set(file.id, file);
    }
    render();
  };
  get('close').onclick = () => dialog.close();
  dialog.oncancel = event => { if (busy) event.preventDefault(); };
  dialog.onclose = () => {
    openEpoch++;
    accountRequest++;
    clearManageListener();
    get('code').value = '';
  };
  get('submit').onclick = () => {
    if (busy) return;
    if (options.task) {
      const { id, generation, group } = options.task;
      return run({ action: 'bind', id, generation, group, account: get('account').value }, () => { dialog.close(); options.done(); });
    }
    const files = [...selected.values()].filter(item => !item.folder);
    const request = unconfirmed ?? {
      action: 'submit', group, ids: files.map(file => file.id),
      strategy: options.text ? get('strategy').value : 'directOnly', directory: options.directory,
    };
    const { ids } = request;
    status(`正在提交 ${ids.length} 个文件…`);
    return run(request, response => {
      const failed = response.items.filter(item => item.error);
      unconfirmed = null;
      if (!failed.length) {
        dialog.close();
        options.done(response.items[0].task);
        return;
      }
      retry = true;
      errors = new Map(failed.map(item => [item.item, item.error]));
      rows = files.filter(file => errors.has(file.id));
      selected = new Map(rows.map(file => [file.id, file]));
      get('search').value = get('type').value = '';
      status(`已接收 ${ids.length - failed.length} 项，以下 ${failed.length} 项待处理。`);
    });
  };
  return input => {
    if (!input || ('task' in input && !input.task)) return;
    openEpoch++;
    clearManageListener();
    options = input;
    provider.value = input.provider || input.task?.provider || provider.value;
    provider.hidden = Boolean(input.task || input.text);
    get('title').textContent = input.task ? `切换账号 · ${input.task.filename}` : input.text ? `${cloudNames[provider.value]}分享` : '个人网盘';
    get('browser').hidden = get('load').hidden = Boolean(input.task);
    get('code').hidden = get('policy').hidden = !input.text;
    get('directory').textContent = `保存到 ${input.directory || ''}`;
    get('strategy').value = 'smart';
    dialog.showModal();
    accounts();
  };
}

export function groupSummary(tasks) {
  let size = 0, downloaded = 0, speed = 0, completed = 0;
  for (const task of tasks) {
    size += task.size;
    downloaded += task.downloaded;
    speed += task.speed;
    if (task.state === 'completed') completed++;
  }
  const percent = size ? downloaded / size : completed / tasks.length;
  return `${completed}/${tasks.length} 项 · ${bytes(downloaded)} / ${bytes(size)} · ${(percent * 100).toFixed(1)}% · ${bytes(speed)}/s · 剩余 ${remaining(speed ? (size - downloaded) / speed : -1)}`;
}

export function installGroups(render, act) {
  const headers = new Map();
  const collapsed = new Set();
  function header(id) {
    const row = document.createElement('div');
    row.className = 'drive-group';
    const toggle = document.createElement('button');
    toggle.className = 'link-btn';
    toggle.onclick = () => {
      if (collapsed.has(id)) collapsed.delete(id);
      else collapsed.add(id);
      render();
    };
    row.append(toggle, document.createElement('span'));
    for (const [action, text] of Object.entries({ Pause: '暂停', Resume: '继续', Retry: '重试失败项', Remove: '删除整组' })) {
      const button = document.createElement('button');
      button.className = 'compact-btn';
      button.textContent = text;
      button.dataset.action = action;
      button.onclick = () => act(action, id);
      row.append(button);
    }
    headers.set(id, row);
    return row;
  }
  return (tasks, items, locked) => {
    const all = new Map();
    for (const task of tasks) {
      if (!task.group) continue;
      if (!all.has(task.group)) all.set(task.group, []);
      all.get(task.group).push(task);
    }
    for (const [id, row] of headers) {
      row.hidden = true;
      if (!all.has(id)) { row.remove(); headers.delete(id); collapsed.delete(id); }
    }
    const grouped = new Map();
    const ordered = [];
    for (const item of items) {
      const id = item.task?.group;
      if (!id) { ordered.push([item]); continue; }
      if (!grouped.has(id)) {
        const members = all.get(id);
        const row = headers.get(id) || header(id);
        row.hidden = false;
        row.firstChild.textContent = `${collapsed.has(id) ? '▸' : '▾'} ${cloudNames[members[0].provider] || '网盘'} · ${id.slice(0, 6)}`;
        row.firstChild.setAttribute('aria-expanded', String(!collapsed.has(id)));
        row.children[1].textContent = groupSummary(members);
        for (const button of row.querySelectorAll('[data-action]')) {
          button.disabled = locked || !members.some(task => applicable(task, button.dataset.action));
        }
        const group = [{ header: row }];
        grouped.set(id, group);
        ordered.push(group);
      }
      if (!collapsed.has(id)) grouped.get(id).push(item);
    }
    return ordered.flat();
  };
}
