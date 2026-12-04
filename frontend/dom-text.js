// setText 只改动实际变化的纯文本；状态栏重复写入会重建文字节点并增加渲染器分配。
export function setText(element, value) {
  const text = value == null ? '' : String(value);
  if (element.textContent !== text) element.textContent = text;
}

// setProperty 相同的 disabled、hidden、title 等赋值仍会触发 DOM 变更；比较真实属性后再写，避免快照空转。
export function setProperty(element, name, value) {
  if (element[name] !== value) element[name] = value;
}

// setAttribute 仅更新实际变化的可访问性标签，保留读屏语义并避免重复生成属性变更记录。
export function setAttribute(element, name, value) {
  const text = String(value);
  if (element.getAttribute(name) !== text) element.setAttribute(name, text);
}
