const STORAGE_KEY = 'opentdm.v2.theme';
const LAST_DIR_KEY = 'opentdm.v2.lastDirectory';

export function readThemePreference() {
  try {
    const value = localStorage.getItem(STORAGE_KEY);
    if (value === 'light' || value === 'dark' || value === 'system') return value;
  } catch { /* ignore storage restrictions */ }
  return 'system';
}

export function applyTheme(preference = readThemePreference()) {
  const mode = preference === 'light' || preference === 'dark' ? preference : 'system';
  const root = document.documentElement;
  if (mode === 'system') {
    const dark = typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: dark)').matches;
    root.dataset.theme = dark ? 'dark' : 'light';
    root.dataset.themePref = 'system';
  } else {
    root.dataset.theme = mode;
    root.dataset.themePref = mode;
  }
  try { localStorage.setItem(STORAGE_KEY, mode); } catch { /* ignore */ }
  return root.dataset.theme;
}

export function initTheme(onChange) {
  applyTheme();
  const mq = typeof matchMedia === 'function' ? matchMedia('(prefers-color-scheme: dark)') : null;
  const sync = () => {
    const resolved = applyTheme(readThemePreference());
    onChange?.(readThemePreference(), resolved);
  };
  mq?.addEventListener?.('change', sync);
  window.addEventListener('storage', event => {
    if (event.key === STORAGE_KEY) sync();
  });
  return {
    getPreference: readThemePreference,
    setPreference(next) {
      const resolved = applyTheme(next);
      onChange?.(readThemePreference(), resolved);
      return resolved;
    },
    toggle() {
      const current = document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light';
      return this.setPreference(current === 'dark' ? 'light' : 'dark');
    },
  };
}

export function readLastDirectory() {
  try { return localStorage.getItem(LAST_DIR_KEY) || ''; } catch { return ''; }
}

export function saveLastDirectory(directory) {
  const clean = String(directory || '').trim();
  if (!clean) return;
  try { localStorage.setItem(LAST_DIR_KEY, clean); } catch { /* ignore */ }
}
