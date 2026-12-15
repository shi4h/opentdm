import { fileCategory } from './unified-model.js';

export function clock(ms) {
  if (!Number.isFinite(ms) || ms < 0) return '--:--';
  const seconds = Math.floor(ms / 1000);
  const pad = n => String(n).padStart(2, '0');
  const hours = Math.floor(seconds / 3600);
  return `${hours ? `${hours}:` : ''}${pad(Math.floor(seconds / 60) % 60)}:${pad(seconds % 60)}`;
}

// 加载、跳转或网络中断时 WebView 可能短暂报告零秒。
export function playbackPosition(video, item) {
  if (!item.ready || item.failed || video.error || video.seeking || !Number.isFinite(video.currentTime)) {
    return item.position;
  }
  if (video.ended) return video.currentTime >= video.duration - 0.15 ? 0 : item.position;
  return Math.max(0, Math.round(video.currentTime * 1000));
}

// WebKit 可能在目标帧到达之前发出 seeked 和 playing。
export function buffering(video, item) {
  if (!item.ready || video.seeking) return true;
  if (video.paused) return false;
  return item.waiting || video.readyState < video.HAVE_FUTURE_DATA || item.seekTime === video.currentTime;
}

export function installViewer(invoke, notify, tasks) {
  const panel = document.querySelector('#viewer');
  const status = document.querySelector('#viewer-status');
  const retry = document.querySelector('#viewer-retry');
  const download = document.querySelector('#viewer-download');
  let video = document.querySelector('#viewer-video');
  let current;
  let closing = false;

  function position() {
    return playbackPosition(video, current);
  }

  async function save(exiting = false) {
    const item = current;
    if (!item || (closing && !exiting)) return;
    item.position = position();
    try {
      await invoke({ action: 'save', session: item.session, position: item.position, sequence: ++item.sequence, exiting });
      item.saveFailed = false;
    } catch (error) {
      if (current === item && !item.saveFailed) notify(error.message);
      item.saveFailed = true;
    }
  }

  function unload() {
    const old = video;
    video = old.cloneNode(false);
    video.removeAttribute('src');
    old.replaceWith(video);
    old.pause();
    old.removeAttribute('src');
    old.load();
  }

  async function close(deleted = false) {
    if (!current) return;
    const session = current.session;
    const pending = deleted ? null : save();
    current = undefined;
    unload();
    panel.hidden = true;
    await pending;
    if (!deleted) await invoke({ action: 'stop', session });
  }

  function show(target, result, autoplay = true) {
    unload();
    const item = { ...target, ...result, ready: false, sequence: 0, autoplay, lastSave: 0 };
    current = item;
    panel.hidden = false;
    document.querySelector('#viewer-name').textContent = item.name;
    video.classList.toggle('audio', fileCategory(item.name) === 'audio');
    const player = video;
    const on = (event, run) => player.addEventListener(event, () => {
      if (current === item && !closing && !item.loading) run();
    });
    function ready() {
      item.ready = true;
      item.waiting = false;
      update();
      if (item.autoplay) player.play().catch(() => {
        if (current === item && !player.error) status.textContent = '点击播放继续';
      });
    }
    on('loadedmetadata', () => {
      if (item.position > 0 && item.position / 1000 < player.duration) {
        player.currentTime = item.position / 1000;
      } else {
        ready();
      }
    });
    on('playing', () => { item.waiting = false; item.autoplay = true; update(); });
    on('waiting', () => { item.waiting = true; update(); });
    on('error', () => { item.failed = true; update(); });
    on('pause', () => {
      if (player.error || item.failed || !item.ready) return;
      item.autoplay = false;
      save();
      update();
    });
    on('ended', () => {
      if (!(player.currentTime >= player.duration - 0.15)) item.failed = true;
      save();
      update();
    });
    on('seeking', update);
    on('seeked', () => {
      item.seekTime = player.currentTime;
      if (!item.ready) {
        if (Math.abs(player.currentTime * 1000 - item.position) <= 250) ready();
        else { item.failed = true; update(); }
        return;
      }
      item.waiting = false;
      save();
      update();
    });
    on('timeupdate', () => {
      if (!item.ready || player.seeking) return;
      if (player.currentTime !== item.seekTime) item.seekTime = undefined;
      item.position = position();
      if (performance.now() - item.lastSave > 1000) {
        item.lastSave = performance.now();
        save();
      }
      update();
    });
    video.src = result.address;
    update();
  }

  async function reload(item, task) {
    if (item.loading || closing || current !== item) return;
    item.loading = true;
    status.textContent = '正在重新缓冲…';
    retry.hidden = true;
    const target = { id: item.id, index: item.index, generation: task.generation };
    await save();
    if (current !== item || closing) return;
    try {
      const result = await invoke({ action: 'play', ...target, internal: true, previous: item.session, resume: true });
      if (current !== item || closing) {
        await invoke({ action: 'stop', session: result.session });
        return;
      }
      show({ ...target, name: item.name }, result, item.autoplay);
    } catch (error) {
      if (current !== item) return;
      item.loading = false;
      item.rejected = task.generation;
      retry.hidden = false;
      status.textContent = error.message;
      update();
    }
  }

  function lookup() { return current && tasks.lookup(current.id, current.index !== null); }
  function update() {
    const item = current;
    if (!item || closing) return;
    const task = lookup();
    if (!task || task.removing || task.state === 'removing') { close(true); return; }
    const paused = task.state === 'paused';
    const failed = task.state === 'failed';
    const stopped = paused || failed;
    const pending = task.operation || task.state === 'queued' || task.state === 'finalizing';
    download.hidden = !stopped && task.state !== 'downloading';
    download.disabled = Boolean(pending || item.loading);
    download.textContent = failed ? '重试下载' : paused ? '继续下载' : '暂停下载';
    if (item.loading || item.rejected === task.generation) return;
    const published = task.state === 'completed' && task.generation === item.generation + 1;
    if (!pending && task.generation !== item.generation && (!published || item.failed)) {
      reload(item, task);
      return;
    }
    retry.hidden = !item.failed || !!pending;
    const hint = failed ? '下载失败，请重试下载以补齐内容' : '下载已暂停，可播放已下载部分';
    if (pending) status.textContent = task.state === 'finalizing' ? '正在发布文件…' : '等待下载就绪…';
    else if (item.failed) status.textContent = stopped ? hint : '暂时无法播放，请重新缓冲或使用外部播放器';
    else if (video.ended) status.textContent = '播放完毕';
    else if (buffering(video, item)) status.textContent = stopped ? hint : '正在缓冲…';
    else status.textContent = `${clock(position())} / ${clock(video.duration * 1000)} · ${stopped ? hint : video.paused ? '播放已暂停' : '播放中'}`;
  }
  retry.addEventListener('click', () => { if (lookup()) reload(current, lookup()); });
  download.addEventListener('click', async () => {
    const task = lookup();
    if (!task) return;
    const action = task.state === 'failed' ? 'Retry' : task.state === 'paused' ? 'Resume' : 'Pause';
    download.disabled = true;
    await tasks.control(task, current.index !== null, action);
    update();
  });
  document.querySelector('#viewer-close').addEventListener('click', () => close().catch(error => notify(error.message)));
  return { show, close, update, shutdown() { closing = true; video.pause(); return save(true); } };
}
