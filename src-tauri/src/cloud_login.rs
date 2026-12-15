//! 独立临时网页窗口只承载对应服务的官方登录。账号资料由原生端直接交给应用服务。
use opentdm_app::metadata::cloud::{CloudError, CloudService, Outcome, Provider};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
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
    let window = WebviewWindowBuilder::new(app, "drive-login", WebviewUrl::External(url.clone()))
        .title(title)
        .inner_size(960., 700.)
        .data_directory(webview_directory.to_path_buf())
        .incognito(true)
        .on_navigation(move |next| {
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
    let mut xunlei_wait = 0u8;
    while start.elapsed() < Duration::from_secs(180) {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if closed.load(Ordering::Acquire) {
            return Err(CloudError::LoginRequired);
        }
        let host = window.0.clone();
        let target = url.clone();
        let mut cookies = tauri::async_runtime::spawn_blocking(move || {
            let cookies = host
                .cookies_for_url(target)
                .map_err(|_| CloudError::LoginRequired)?;
            let allowed: &[&str] = match provider {
                Provider::Uc => &[
                    "__pus", "__puus", "ctoken", "csrf", "__kp", "__kps", "__ktd",
                ],
                _ => &["pan_token", "deviceid"],
            };
            Ok::<_, CloudError>(
                cookies
                    .into_iter()
                    .filter(|cookie| {
                        allowed.contains(&cookie.name())
                            && !cookie.value().is_empty()
                            && cookie.domain().is_none_or(|d| {
                                let host = d.trim_start_matches('.').to_ascii_lowercase();
                                host == domain || host.ends_with(&format!(".{domain}"))
                            })
                    })
                    .map(|cookie| (cookie.name().to_owned(), cookie.value().to_owned()))
                    .collect::<BTreeMap<_, _>>(),
            )
        })
        .await
        .map_err(|_| CloudError::Retry)??;
        if provider == Provider::Uc {
            if cookies.contains_key("__pus") && cookies.contains_key("__puus") {
                match cloud.uc_login(cookies).await {
                    Err(CloudError::Retry) => continue,
                    other => return other,
                }
            }
        } else if let Some(token) = cookies.remove("pan_token") {
            let device = cookies.remove("deviceid").unwrap_or_default();
            if device.is_empty() && xunlei_wait < 2 {
                // 等待页面完成 deviceid 写入后再校验，避免过早销毁登录窗口。
                xunlei_wait += 1;
                continue;
            }
            match cloud.xunlei_login(token, device).await {
                Err(CloudError::Retry) => continue,
                other => return other,
            }
        }
    }
    Err(CloudError::LoginRequired)
}
