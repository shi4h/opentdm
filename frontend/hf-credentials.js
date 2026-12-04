import { createCredentialState } from './credential-state.js';

// installHFCredentials 延用现有懒创建 dialog，只在用户打开时读取状态，不增加空闲轮询。
export function installHFCredentials({ call, isClosing }) {
  const entry = document.querySelector('#hf-credentials');
  let dialog;
  let input;
  let controller;

  // ensure 首次使用才创建输入控件，关闭、保存或页面销毁时都撤掉可见 Token。
  function ensure() {
    if (dialog) return;
    document.body.append(document.querySelector('#hf-template').content.cloneNode(true));
    dialog = document.querySelector('#hf-dialog');
    input = document.querySelector('#hf-token');
    controller = createCredentialState({
      read: () => call('HFTokenStatus'), save: token => call('SaveHFToken', token), clear: () => call('ClearHFToken'),
      render: state => {
        document.querySelector('#hf-status').textContent = state.busy ? '正在处理…' : state.configured ? '已配置 Token，保存新值可替换。' : '未配置 Token，公开文件可直接下载。';
        document.querySelector('#hf-error').textContent = state.error;
        document.querySelector('#hf-notice').textContent = state.notice;
        document.querySelector('#hf-save').disabled = state.busy;
        document.querySelector('#hf-clear').disabled = state.busy || !state.canClear;
        input.disabled = state.busy;
        input.setAttribute('aria-invalid', String(Boolean(state.error)));
        dialog.setAttribute('aria-busy', String(state.busy));
        if (state.error && !state.busy) input.focus();
      },
    });
    // 表单阻止浏览器导航；输入在绑定请求开始前清空，不等待网络回执才撤掉明文。
    document.querySelector('#hf-form').addEventListener('submit', event => {
      event.preventDefault();
      const token = input.value.trim();
      input.value = '';
      controller.save(token);
    });
    document.querySelector('#hf-clear').addEventListener('click', () => { input.value = ''; controller.clear(); });
    document.querySelector('#hf-close').addEventListener('click', () => dialog.close());
    dialog.addEventListener('close', () => {
      // close 事件异步到达；快速重开后不能让旧事件作废新读取、清空新输入或抢走焦点。
      if (dialog.open) return;
      input.value = '';
      controller.close();
      entry.focus();
    });
  }

  // open 使用现有模态焦点规则；退出过程中拒绝新配置操作，后端仍会再次校验。
  function open() {
    if (isClosing()) return;
    ensure();
    input.value = '';
    dialog.showModal();
    document.querySelector('#hf-close').focus();
    controller.open();
  }
  entry.addEventListener('click', open);
  window.addEventListener('pagehide', () => { if (input) input.value = ''; controller?.close(); }, { once: true });
}
