//! 独立临时网页窗口只承载对应服务的官方登录。账号资料由原生端直接交给应用服务。
use opentdm_app::metadata::cloud::{CloudError, CloudService, Outcome, Provider};
use std::{
    collections::{hash_map::RandomState, BTreeMap},
    hash::BuildHasher,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

struct LoginWindow(WebviewWindow);
impl Drop for LoginWindow {
    fn drop(&mut self) {
        let _ = self.0.destroy();
    }
}

fn capture_nonce() -> String {
    let first = RandomState::new().hash_one(0x584c_0001u64);
    let second = RandomState::new().hash_one(0x584c_0002u64);
    format!("{first:016x}{second:016x}")
}

fn parse_xunlei_capture(fragment: &str) -> Option<(String, String)> {
    let parsed = tauri::Url::parse(&format!("https://opentdm.invalid/?{fragment}")).ok()?;
    let mut token = String::new();
    let mut device = String::new();
    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "token" => token = value.into_owned(),
            "device" => device = value.into_owned(),
            _ => {}
        }
    }
    let token = token.trim().to_owned();
    if token.is_empty() {
        return None;
    }
    Some((token, device.trim().to_owned()))
}

fn xunlei_capture_script(path: &str) -> String {
    format!(
        r#"(() => {{
try {{
  if (location.hostname !== 'pan.xunlei.com') return;
  let token = '';
  for (let i = 0; i < localStorage.length; i++) {{
    const key = localStorage.key(i);
    if (!key || !key.startsWith('credentials_')) continue;
    const raw = localStorage.getItem(key);
    if (!raw) continue;
    try {{
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed.access_token === 'string' && parsed.access_token) {{
        token = parsed.access_token;
        break;
      }}
    }} catch (_) {{}}
  }}
  if (!token) return;
  const device = localStorage.getItem('deviceid') || '';
  const sig = token + '|' + device;
  if (window.__opentdm_xl_sig === sig) return;
  window.__opentdm_xl_sig = sig;
  location.assign('https://opentdm.invalid{path}#token=' + encodeURIComponent(token) + '&device=' + encodeURIComponent(device));
}} catch (_) {{}}
}})();"#
    )
}

pub async fn authorize(
    app: &AppHandle,
    cloud: &CloudService,
    provider: Provider,
    webview_directory: &Path,
    lock: &tokio::sync::Mutex<()>,
) -> Outcome<()> {
    let _guard = lock.try_lock().map_err(|_| CloudError::Retry)?;
    let (title, origin, domain) = match provider {
        Provider::Uc => ("登录 UC 网盘", "https://drive.uc.cn/", "uc.cn"),
        Provider::Xunlei => ("登录迅雷云盘", "https://pan.xunlei.com/", "xunlei.com"),
        _ => return Err(CloudError::Unavailable),
    };
    let url = tauri::Url::parse(origin).map_err(|_| CloudError::Unavailable)?;
    let cookie_targets: Vec<tauri::Url> = match provider {
        Provider::Uc => vec![
            url.clone(),
            tauri::Url::parse("https://pc-api.uc.cn/").map_err(|_| CloudError::Unavailable)?,
        ],
        _ => vec![url.clone()],
    };
    let capture_path = format!("/{}", capture_nonce());
    let xunlei_script = xunlei_capture_script(&capture_path);
    let captured_xunlei: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    let capture_sink = captured_xunlei.clone();
    let capture_match = capture_path.clone();
    let window = WebviewWindowBuilder::new(app, "drive-login", WebviewUrl::External(url.clone()))
        .title(title)
        .inner_size(960., 700.)
        .data_directory(webview_directory.to_path_buf())
        .incognito(true)
        .on_navigation(move |next| {
            // 迅雷网页版将登录令牌保存在 localStorage，通过被拦截的无效域导航回传给原生端，不产生网络请求。
            if provider == Provider::Xunlei
                && next.scheme() == "https"
                && next.host_str() == Some("opentdm.invalid")
                && next.path() == capture_match
            {
                if let Some(parsed) = next.fragment().and_then(parse_xunlei_capture) {
                    *capture_sink.lock().unwrap() = Some(parsed);
                }
                return false;
            }
            next.scheme() == "https"
                && next.port().is_none()
                && next
                    .domain()
                    .is_some_and(|host| host == domain || host.ends_with(&format!(".{domain}")))
        })
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .on_download(|_, _| false)
        .build()
        .map_err(|_| CloudError::Unavailable)?;
    let closed = Arc::new(AtomicBool::new(false));
    let closed_flag = closed.clone();
    window.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
        ) {
            closed_flag.store(true, Ordering::Release);
        }
    });
    let window = LoginWindow(window);
    let start = Instant::now();
    let mut uc_wait = 0u8;
    let mut xunlei_wait = 0u8;
    let mut pending_xunlei: Option<(String, String)> = None;
    let mut last_rejected: Option<String> = None;
    while start.elapsed() < Duration::from_secs(180) {
        if provider == Provider::Xunlei {
            let _ = window.0.eval(&xunlei_script);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        if closed.load(Ordering::Acquire) {
            return Err(CloudError::LoginRequired);
        }
        let host = window.0.clone();
        let targets = cookie_targets.clone();
        let mut cookies = tauri::async_runtime::spawn_blocking(move || {
            let allowed: &[&str] = match provider {
                Provider::Uc => &[
                    "__pus", "__puus", "__uid", "__sid", "ctoken", "csrf", "__kp", "__kps", "__ktd",
                ],
                _ => &["pan_token", "deviceid"],
            };
            let mut merged = BTreeMap::new();
            for target in targets {
                let cookies = host
                    .cookies_for_url(target)
                    .map_err(|_| CloudError::LoginRequired)?;
                for cookie in cookies {
                    if allowed.contains(&cookie.name())
                        && !cookie.value().is_empty()
                        && cookie.domain().is_none_or(|d| {
                            let host = d.trim_start_matches('.').to_ascii_lowercase();
                            host == domain || host.ends_with(&format!(".{domain}"))
                        })
                    {
                        merged.insert(cookie.name().to_owned(), cookie.value().to_owned());
                    }
                }
            }
            Ok::<_, CloudError>(merged)
        })
        .await
        .map_err(|_| CloudError::Retry)??;
        if provider == Provider::Uc {
            if cookies.contains_key("__pus") {
                if !cookies.contains_key("__puus") && uc_wait < 2 {
                    // 等待页面完成 __puus 与 __uid 写入，避免过早校验。
                    uc_wait += 1;
                    continue;
                }
                let sig = format!(
                    "{}|{}|{}",
                    cookies.get("__pus").map(String::as_str).unwrap_or(""),
                    cookies.get("__puus").map(String::as_str).unwrap_or(""),
                    cookies.get("__uid").map(String::as_str).unwrap_or(""),
                );
                if last_rejected.as_deref() == Some(sig.as_str()) {
                    continue;
                }
                match cloud.uc_login(cookies).await {
                    Err(CloudError::Retry) => continue,
                    Err(CloudError::LoginRequired) => {
                        last_rejected = Some(sig);
                        continue;
                    }
                    other => return other,
                }
            }
        } else {
            if let Some(captured) = captured_xunlei.lock().unwrap().take() {
                pending_xunlei = Some(captured);
            }
            let cookie_token = cookies.remove("pan_token");
            let cookie_device = cookies.remove("deviceid").unwrap_or_default();
            let candidate = if let Some((token, device)) = pending_xunlei.clone() {
                let device = if device.is_empty() {
                    cookie_device
                } else {
                    device
                };
                Some((token, device))
            } else {
                cookie_token.map(|token| (token, cookie_device))
            };
            if let Some((token, device)) = candidate {
                if device.is_empty() && xunlei_wait < 2 {
                    // 等待页面完成 deviceid 写入后再校验，避免过早销毁登录窗口。
                    xunlei_wait += 1;
                    continue;
                }
                let sig = format!("{token}|{device}");
                if last_rejected.as_deref() == Some(sig.as_str()) {
                    continue;
                }
                match cloud.xunlei_login(token, device).await {
                    Err(CloudError::Retry) => continue,
                    Err(CloudError::LoginRequired) => {
                        last_rejected = Some(sig);
                        continue;
                    }
                    other => return other,
                }
            }
        }
    }
    Err(CloudError::LoginRequired)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xunlei_capture_fragment_with_encoded_values() {
        let (token, device) =
            parse_xunlei_capture("token=eyJ.a%2Bb%2Fc&device=wdi10.abcdef.1").unwrap();
        assert_eq!(token, "eyJ.a+b/c");
        assert_eq!(device, "wdi10.abcdef.1");
        assert!(parse_xunlei_capture("token=&device=abc").is_none());
        assert!(parse_xunlei_capture("device=abc").is_none());
    }
}
