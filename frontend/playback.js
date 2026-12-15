import { fileCategory } from './unified-model.js';
import { clock, installViewer } from './viewer.js';

export function isMedia(name) {
  return ['audio', 'video'].includes(fileCategory(name)) || /\.(?:m2ts|m4v|opus|wma|wmv|mka|mpeg|mpg|oga|ogv)$/i.test(name);
}

export function installPlayback(call, notify, tasks) {
  const element = id => document.getElementById(id);
  const dialog = element('play-dialog');
  const files = element('play-file');
  const external = element('play-start');
  const internal = element('play-internal');
  const stop = element('play-stop');
  const message = element('play-message');
  const resume = element('resume-check');
  const history = element('history-dialog');
  let target;
  let revision = 0;
  let choice = 0;
  let configured;
  let launching = false;
  let configuring = false;
  let configSerial = 0;
  let historySerial = 0;

  async function invoke(request) {
    const result = await call(request);
    if (result.error) throw new Error(result.error);
    return result;
  }
  const viewer = installViewer(invoke, notify, tasks);

  function buttons() {
    internal.disabled = launching || !target?.name;
    external.disabled = internal.disabled || !configured?.player;
    files.disabled = launching || files.options.length < 2;
    stop.disabled = launching;
    element('play-choose').disabled = launching || configuring;
    const settingsChoose = element('player-choose');
    if (settingsChoose) settingsChoose.disabled = configuring;
  }
  async function configure(choose = false) {
    if (choose && configuring) return;
    const serial = ++configSerial;
    if (choose) {
      configuring = true;
      buttons();
    }
    try {
      const result = await invoke({ action: choose ? 'choose' : 'status' });
      if (serial !== configSerial) return;
      configured = result;
      for (const label of document.querySelectorAll('[data-player-path]')) {
        label.textContent = configured.player || '请选择本机播放器程序';
      }
      stop.hidden = !configured.active;
      element('play-support').textContent = configured.player && !configured.reports
        ? '此外部播放器从头播放。续播位置由内置播放器记录。' : '';
      buttons();
    } catch (error) {
      if (serial !== configSerial) return;
      const label = dialog.open ? message : choose ? element('player-path') : null;
      if (label) label.textContent = error.message;
    } finally {
      if (choose) {
        configuring = false;
        buttons();
      }
    }
  }

  async function selected() {
    if (!target || !files.options.length) return;
    const option = files.selectedOptions[0];
    if (!option) return;
    const serial = ++choice;
    const index = files.value === '' ? null : Number(files.value);
    const { id, generation } = target;
    target.name = '';
    element('play-resume').hidden = true;
    buttons();
    try {
      const { position } = await invoke({ action: 'position', id, generation, index });
      if (serial !== choice) return;
      const currentOption = files.selectedOptions[0];
      if (!currentOption) return;
      target = { id, generation, index, name: currentOption.textContent };
      resume.checked = position > 0;
      element('play-resume').hidden = !position;
      element('play-resume').querySelector('span').textContent = `从 ${clock(position)} 继续播放`;
      buttons();
    } catch (error) { if (serial === choice) message.textContent = error.message; }
  }

  async function start(inside) {
    if (launching || !target?.name) return;
    launching = true;
    buttons();
    const { id, generation, index, name } = target;
    try {
      await viewer.close();
      const result = await invoke({ action: 'play', id, generation, index, internal: inside, resume: resume.checked });
      dialog.close();
      if (inside) viewer.show({ id, generation, index, name }, result);
      else notify('已启动外部播放器。', false);
    } catch (error) { message.textContent = error.message; }
    finally { launching = false; buttons(); }
  }

  async function open(task, bt = false, file = null) {
    if (!task || dialog.open) return;
    const current = ++revision;
    target = { id: task.id, generation: task.generation };
    files.replaceChildren();
    element('play-resume').hidden = true;
    stop.hidden = true;
    message.textContent = '';
    buttons();
    dialog.showModal();
    try {
      const choices = bt ? (await invoke({ action: 'files', ...target })).files.filter(f => isMedia(f.name))
        : [{ name: task.filename, index: '' }];
      if (current !== revision) return;
      for (const item of choices) files.add(new Option(item.name, String(item.index)));
      if (file !== null && choices.some(item => String(item.index) === String(file))) {
        files.value = String(file);
      }
      if (!choices.length) message.textContent = '已选文件中没有可播放的音视频。';
      else if (['paused', 'failed'].includes(task.state)) message.textContent = '可播放已下载的部分，遇到缺口时请继续下载。';
      await Promise.all([configure(), selected()]);
    } catch (error) { if (current === revision) message.textContent = error.message; }
  }

  element('history-open').addEventListener('click', async () => {
    const serial = ++historySerial;
    const list = element('history-list');
    list.textContent = '正在读取…';
    history.showModal();
    try {
      const result = await invoke({ action: 'history' });
      if (serial !== historySerial || !history.open) return;
      list.textContent = result.history.length ? '' : '暂无播放记录';
      for (const item of result.history) {
        const button = document.createElement('button');
        const name = document.createElement('span');
        name.className = 'history-name';
        name.textContent = item.name;
        name.title = item.name;
        const time = document.createElement('time');
        time.textContent = item.position ? clock(item.position) : '从头播放';
        button.append(name, time);
        button.addEventListener('click', () => {
          const bt = item.index !== null;
          const task = tasks.lookup(item.id, bt);
          if (!task) { notify('请等待任务列表更新后重试。'); return; }
          if (task.removing || task.state === 'removing' || task.state === 'queued') {
            notify('任务尚未就绪或正在删除，请稍后重试。');
            return;
          }
          history.close();
          open(task, bt, item.index);
        });
        list.append(button);
      }
    } catch (error) {
      if (serial === historySerial && history.open) list.textContent = error.message;
    }
  });
  element('history-close').addEventListener('click', () => history.close());
  history.addEventListener('close', () => { historySerial++; });
  element('play-choose').addEventListener('click', () => configure(true));
  element('play-close').addEventListener('click', () => { if (!launching) dialog.close(); });
  dialog.addEventListener('cancel', event => { if (launching) event.preventDefault(); });
  dialog.addEventListener('close', () => { revision++; choice++; target = undefined; });
  stop.addEventListener('click', async () => {
    if (launching) return;
    launching = true;
    buttons();
    try {
      await viewer.close();
      await invoke({ action: 'stop' });
      dialog.close();
      notify('播放已结束。', false);
    } catch (error) { message.textContent = error.message; }
    finally { launching = false; buttons(); }
  });
  external.addEventListener('click', () => start(false));
  internal.addEventListener('click', () => start(true));
  files.addEventListener('change', selected);
  return { open, configure, update: viewer.update, shutdown: viewer.shutdown };
}
