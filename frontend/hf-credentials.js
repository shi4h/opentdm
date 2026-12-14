import { createCredentialState } from './credential-state.js';

// installHFCredentials 承载于统一“设置”弹窗中，兼管外观主题切换与 HuggingFace 凭据安全管理。
export function installHFCredentials({ read, save, clear, isClosing, theme, openCloud, openSchedule, playback }) {
  const entry = document.querySelector('#settings-open');
  const indicator = document.querySelector('#hf-indicator');
  let dialog;
  let input;
  let controller;

  function syncThemeButtons() {
    if (!dialog || !theme) return;
    const pref = theme.getPreference();
    for (const button of dialog.querySelectorAll('[data-theme-choice]')) {
      button.setAttribute('aria-pressed', String(button.dataset.themeChoice === pref));
    }
  }

  function ensure() {
    if (dialog) return;
    document.body.append(document.querySelector('#settings-template').content.cloneNode(true));
    dialog = document.querySelector('#settings-dialog');
    input = document.querySelector('#hf-token');
    document.querySelector('#player-choose').addEventListener('click', () => playback.configure(true));
    document.querySelector('#schedule-open').addEventListener('click', openSchedule);
    document.querySelector('#cloud-open').addEventListener('click', openCloud);

    for (const button of dialog.querySelectorAll('[data-theme-choice]')) {
      button.addEventListener('click', () => {
        theme?.setPreference(button.dataset.themeChoice);
        syncThemeButtons();
      });
    }

    controller = createCredentialState({
      read,
      save,
      clear,
      render: state => {
        document.querySelector('#hf-status').textContent = state.busy
          ? '正在处理…'
          : state.configured
            ? '已配置 Token，保存新值可替换。'
            : '未配置 Token，公开模型与普通文件可直接下载。';
        document.querySelector('#hf-error').textContent = state.error;
        document.querySelector('#hf-notice').textContent = state.notice;
        document.querySelector('#hf-save').disabled = state.busy;
        document.querySelector('#hf-clear').disabled = state.busy || !state.canClear;
        input.disabled = state.busy;
        input.setAttribute('aria-invalid', String(Boolean(state.error)));
        dialog.setAttribute('aria-busy', String(state.busy));
        if (indicator) indicator.hidden = !state.configured;
        if (state.error && !state.busy) input.focus();
      },
    });

    document.querySelector('#hf-form').addEventListener('submit', event => {
      event.preventDefault();
      const token = input.value.trim();
      input.value = '';
      controller.save(token);
    });
    document.querySelector('#hf-clear').addEventListener('click', () => {
      input.value = '';
      controller.clear();
    });
    document.querySelector('#hf-close').addEventListener('click', () => dialog.close());
    document.querySelector('#settings-x')?.addEventListener('click', () => dialog.close());
    dialog.addEventListener('close', () => {
      if (dialog.open) return;
      input.value = '';
      controller.close();
      entry?.focus();
    });
  }

  function open() {
    if (isClosing()) return;
    ensure();
    input.value = '';
    syncThemeButtons();
    dialog.showModal();
    playback.configure();
    document.querySelector('#hf-close').focus();
    controller.open();
  }

  entry?.addEventListener('click', open);
  window.addEventListener('pagehide', () => { if (input) input.value = ''; controller?.close(); }, { once: true });

  return Object.freeze({ open, syncThemeButtons });
}
