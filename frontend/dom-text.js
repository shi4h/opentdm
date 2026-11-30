// setText 只改动实际变化的纯文本；状态栏重复写入会重建文字节点并增加渲染器分配。
export function setText(element, value) {
  const text = value == null ? '' : String(value);
  if (element.textContent !== text) element.textContent = text;
}
