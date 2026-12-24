//! Internal runtime seam for the updater subsystem.
//!
//! Centralizes HTTP transport (with proxy detection), Windows registry querying
//! and parsing, background task scheduling, installer process execution, and
//! handshake wait timing so production and deterministic test adapters satisfy
//! the same private seam.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

use super::install::{self, InstallType};

/// Hide the console window of spawned subprocesses on Windows GUI hosts.
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Capture a process's output without flashing a console window on Windows.
pub(crate) fn output_no_window(
    program: impl AsRef<OsStr>,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> std::io::Result<Output> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output()
}

/// Stream handle returned by the runtime's transport layer for installer downloads.
pub(super) struct DownloadStream {
    pub(super) reader: Box<dyn Read + Send>,
    pub(super) total_bytes: Option<u64>,
}

/// Private runtime seam shared across version checks, downloads, verification,
/// and installation pipelines.
pub(super) trait UpdaterRuntime: Send + Sync {
    fn get_releases(&self, url: &str) -> Result<(u16, String), String>;
    fn fetch_text(&self, url: &str) -> Result<String, String>;
    fn open_download(&self, url: &str) -> Result<DownloadStream, String>;

    fn spawn_task(&self, name: &'static str, task: Box<dyn FnOnce() + Send>)
        -> std::io::Result<()>;

    fn update_dir(&self) -> PathBuf;
    fn handshake_dir(&self) -> PathBuf;

    fn open_file(&self, path: &Path) -> std::io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(std::fs::File::open(path)?))
    }

    fn remove_file(&self, path: &Path) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }

    fn launch_installer(
        &self,
        installer_path: &Path,
        install_dir: &Path,
        handshake_file: &Path,
        caller_pid: u32,
    ) -> Result<(), String>;

    fn detect_install_type(&self) -> InstallType;

    fn open_url(&self, url: &str) -> Result<(), String>;

    fn reveal_in_file_manager(&self, path: &Path) -> Result<(), String>;

    fn launch_local_installer(&self, installer_path: &Path) -> Result<(), String>;

    fn exit_app(&self);

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }

    fn handshake_timeout(&self) -> Duration {
        Duration::from_secs(15)
    }

    fn handshake_poll_interval(&self) -> Duration {
        Duration::from_millis(100)
    }
}

/// Production adapter backed by `ureq`, OS threads, system paths, and real time.
pub(super) struct SystemUpdaterRuntime;

impl SystemUpdaterRuntime {
    fn build_agent(connect_secs: u64, read_secs: u64) -> ureq::Agent {
        let mut builder = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(connect_secs))
            .timeout_read(Duration::from_secs(read_secs))
            .user_agent(&format!("devtoys-rs/{}", crate::version::CURRENT_VERSION));

        if let Some(proxy_url) = detect_proxy_url() {
            if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
                builder = builder.proxy(proxy);
            }
        }

        builder.build()
    }
}

impl UpdaterRuntime for SystemUpdaterRuntime {
    fn get_releases(&self, url: &str) -> Result<(u16, String), String> {
        let agent = Self::build_agent(10, 15);
        let response = agent
            .get(url)
            .set("Accept", "application/vnd.github+json")
            .call();

        match response {
            Ok(resp) => {
                let status = resp.status();
                let body = resp
                    .into_string()
                    .map_err(|e| format!("读取响应内容失败: {e}"))?;
                Ok((status, body))
            }
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                if code == 403 || code == 429 {
                    Err("GitHub API 请求过于频繁（触发速率限制），请稍后重试".into())
                } else if code == 404 {
                    Ok((404, body))
                } else {
                    Err(format!("GitHub API 返回错误状态码 {code}"))
                }
            }
            Err(ureq::Error::Transport(e)) => {
                let err_str = e.to_string();
                let friendly_msg = if err_str.contains("10054")
                    || err_str.contains("Connection reset")
                    || err_str.contains("forcibly closed")
                    || err_str.contains("tls connection init failed")
                {
                    "连接 GitHub 服务器被重置，请检查网络连接或代理设置后重试".to_string()
                } else if err_str.contains("timed out") || err_str.contains("Timeout") {
                    "连接 GitHub 服务器超时，请检查网络连接后重试".to_string()
                } else if err_str.contains("dns") || err_str.contains("resolve") {
                    "GitHub 域名解析失败，请检查 DNS 或网络连接后重试".to_string()
                } else {
                    "无法连接到 GitHub 更新服务器，请检查网络设置后重试".to_string()
                };
                Err(friendly_msg)
            }
        }
    }

    fn fetch_text(&self, url: &str) -> Result<String, String> {
        let agent = Self::build_agent(10, 10);
        let resp = agent.get(url).call().map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("请求校验文件失败（HTTP {code}）"),
            ureq::Error::Transport(_) => "网络连接超时或中断，获取校验文件失败".to_string(),
        })?;
        resp.into_string()
            .map_err(|e| format!("读取校验文件内容失败：{e}"))
    }

    fn open_download(&self, url: &str) -> Result<DownloadStream, String> {
        let agent = Self::build_agent(15, 20);
        let resp = agent.get(url).call().map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("下载请求失败（HTTP {code}）"),
            ureq::Error::Transport(_) => "网络连接中断或失败，请检查网络设置后重试".to_string(),
        })?;
        let total_bytes = resp
            .header("Content-Length")
            .and_then(|val| val.parse::<u64>().ok());
        Ok(DownloadStream {
            reader: resp.into_reader(),
            total_bytes,
        })
    }

    fn spawn_task(
        &self,
        name: &'static str,
        task: Box<dyn FnOnce() + Send>,
    ) -> std::io::Result<()> {
        thread::Builder::new()
            .name(name.into())
            .spawn(task)
            .map(|_| ())
    }

    fn update_dir(&self) -> PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("devtoys-rs")
            .join("updates")
    }

    fn handshake_dir(&self) -> PathBuf {
        std::env::temp_dir().join("devtoys-updates")
    }

    fn launch_installer(
        &self,
        installer_path: &Path,
        install_dir: &Path,
        handshake_file: &Path,
        caller_pid: u32,
    ) -> Result<(), String> {
        let mut cmd = Command::new(installer_path);
        cmd.args([
            "/SP-",
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            &format!("/DIR={}", install_dir.display()),
            "/UPDATE_MODE=1",
            &format!("/CALLER_PID={caller_pid}"),
            &format!("/HANDSHAKE_FILE={}", handshake_file.display()),
        ]);

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        cmd.spawn().map_err(|e| format!("启动安装程序失败：{e}"))?;
        Ok(())
    }

    fn detect_install_type(&self) -> InstallType {
        install::detect_install_type()
    }

    fn open_url(&self, url: &str) -> Result<(), String> {
        #[cfg(windows)]
        {
            Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", url])
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("打开浏览器失败：{e}"))
        }
        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg(url)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("打开浏览器失败：{e}"))
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            Command::new("xdg-open")
                .arg(url)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("打开浏览器失败：{e}"))
        }
    }

    fn reveal_in_file_manager(&self, path: &Path) -> Result<(), String> {
        #[cfg(windows)]
        {
            Command::new("explorer")
                .args(["/select,", &path.to_string_lossy()])
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("打开文件所在文件夹失败：{e}"))
        }
        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .args(["-R", &path.to_string_lossy()])
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("打开文件所在文件夹失败：{e}"))
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            let target = path.parent().unwrap_or(path);
            Command::new("xdg-open")
                .arg(target)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("打开文件所在文件夹失败：{e}"))
        }
    }

    fn launch_local_installer(&self, installer_path: &Path) -> Result<(), String> {
        Command::new(installer_path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("启动本地安装包失败：{e}"))
    }

    fn exit_app(&self) {
        std::process::exit(0);
    }
}

pub(crate) fn detect_proxy_url() -> Option<String> {
    let env_vars = [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ];
    for var in env_vars {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(normalize_proxy_url(trimmed));
            }
        }
    }

    #[cfg(windows)]
    {
        if let Some(proxy) = read_windows_registry_proxy() {
            return Some(proxy);
        }
    }

    None
}

pub(crate) fn normalize_proxy_url(raw: &str) -> String {
    let s = raw.trim();
    if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("socks5://") {
        s.to_string()
    } else {
        format!("http://{s}")
    }
}

pub(crate) fn parse_proxy_server_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains(';') {
        for part in trimmed.split(';') {
            let part = part.trim();
            if let Some(target) = part.strip_prefix("https=") {
                return Some(normalize_proxy_url(target));
            }
        }
        for part in trimmed.split(';') {
            let part = part.trim();
            if let Some(target) = part.strip_prefix("http=") {
                return Some(normalize_proxy_url(target));
            }
        }
    }
    Some(normalize_proxy_url(trimmed))
}

/// Parses a value entry from `reg query` output by exact value name and type.
pub(crate) fn parse_reg_value(
    output: &str,
    value_name: &str,
    expected_types: &[&str],
) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim_start();
        let Some(after_name) = trimmed.strip_prefix(value_name) else {
            continue;
        };
        if !after_name.starts_with(char::is_whitespace) {
            continue;
        }
        let after_name = after_name.trim_start();
        for value_type in expected_types {
            if let Some(after_type) = after_name.strip_prefix(value_type) {
                if after_type.is_empty() || after_type.starts_with(char::is_whitespace) {
                    let value = after_type.trim();
                    if !value.is_empty() {
                        return Some(value.to_string());
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn parse_reg_sz(output: &str, value_name: &str) -> Option<String> {
    parse_reg_value(output, value_name, &["REG_SZ", "REG_EXPAND_SZ"])
}

pub(crate) fn parse_reg_dword(output: &str, value_name: &str) -> Option<u32> {
    let raw = parse_reg_value(output, value_name, &["REG_DWORD"])?;
    if let Some(hex_str) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u32::from_str_radix(hex_str, 16).ok()
    } else {
        raw.parse::<u32>().ok()
    }
}

/// Extracts the active proxy URL from a single `reg query` dump of Internet Settings.
pub(crate) fn parse_windows_proxy_from_reg_output(output: &str) -> Option<String> {
    if parse_reg_dword(output, "ProxyEnable") != Some(1) {
        return None;
    }
    let server = parse_reg_sz(output, "ProxyServer")?;
    parse_proxy_server_string(&server)
}

#[cfg(windows)]
pub(crate) fn query_registry_key(key: &str, value_name: Option<&str>) -> Option<String> {
    let mut args = vec!["query", key];
    if let Some(name) = value_name {
        args.push("/v");
        args.push(name);
    }
    let out = output_no_window("reg", args).ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(windows)]
pub(crate) fn query_registry_sz(key: &str, value_name: &str) -> Option<String> {
    let stdout = query_registry_key(key, Some(value_name))?;
    parse_reg_sz(&stdout, value_name)
}

#[cfg(windows)]
fn read_windows_registry_proxy() -> Option<String> {
    let stdout = query_registry_key(
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        None,
    )?;
    parse_windows_proxy_from_reg_output(&stdout)
}

#[cfg(test)]
pub(super) mod test_support {
    use super::*;
    use std::collections::VecDeque;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    type DownloadFactory = Box<dyn Fn(&str) -> Result<DownloadStream, String> + Send>;
    type OpenFileHandler = Box<dyn Fn(&Path) -> std::io::Result<Box<dyn Read + Send>> + Send>;
    type TaskSpawner =
        Box<dyn Fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send>;
    type LaunchHandler = Box<dyn Fn(&Path, &Path, &Path, u32) -> Result<(), String> + Send>;
    type SleepHook = Box<dyn Fn(usize, Duration) + Send>;
    type ReleasesHandler = Box<dyn Fn(&str) -> Result<(u16, String), String> + Send>;

    /// Deterministic test adapter satisfying the private `UpdaterRuntime` seam
    /// without real network calls, real registry access, or real timeout sleeps.
    pub(crate) struct TestRuntime {
        _temp_dir: Option<tempfile::TempDir>,
        update_dir: PathBuf,
        handshake_dir: PathBuf,
        releases_response: Mutex<Result<(u16, String), String>>,
        releases_queue: Mutex<VecDeque<Result<(u16, String), String>>>,
        releases_handler: Mutex<Option<ReleasesHandler>>,
        releases_calls: AtomicUsize,
        default_text_response: Mutex<Result<String, String>>,
        download_factory: Mutex<Option<DownloadFactory>>,
        open_file_handler: Mutex<Option<OpenFileHandler>>,
        remove_failures: Mutex<VecDeque<String>>,
        task_spawner: Mutex<Option<TaskSpawner>>,
        launch_handler: Mutex<Option<LaunchHandler>>,
        launched_handshakes: Mutex<Vec<PathBuf>>,
        install_type: Mutex<InstallType>,
        detect_install_type_calls: AtomicUsize,
        opened_urls: Mutex<Vec<String>>,
        revealed_paths: Mutex<Vec<PathBuf>>,
        local_installer_launches: Mutex<Vec<PathBuf>>,
        local_installer_error: Mutex<Option<String>>,
        exited: AtomicBool,
        clock: Mutex<Instant>,
        handshake_timeout: Duration,
        handshake_poll_interval: Duration,
        sleep_calls: AtomicUsize,
        on_sleep: Mutex<Option<SleepHook>>,
    }

    impl TestRuntime {
        pub(crate) fn new() -> Self {
            let temp = tempfile::tempdir().expect("create test runtime tempdir");
            let update_dir = temp.path().join("updates");
            let handshake_dir = temp.path().join("handshakes");
            Self {
                _temp_dir: Some(temp),
                update_dir,
                handshake_dir,
                releases_response: Mutex::new(Ok((200, "[]".into()))),
                releases_queue: Mutex::new(VecDeque::new()),
                releases_handler: Mutex::new(None),
                releases_calls: AtomicUsize::new(0),
                default_text_response: Mutex::new(Err("no mock text response configured".into())),
                download_factory: Mutex::new(None),
                open_file_handler: Mutex::new(None),
                remove_failures: Mutex::new(VecDeque::new()),
                task_spawner: Mutex::new(None),
                launch_handler: Mutex::new(None),
                launched_handshakes: Mutex::new(Vec::new()),
                install_type: Mutex::new(InstallType::PortableOrDev),
                detect_install_type_calls: AtomicUsize::new(0),
                opened_urls: Mutex::new(Vec::new()),
                revealed_paths: Mutex::new(Vec::new()),
                local_installer_launches: Mutex::new(Vec::new()),
                local_installer_error: Mutex::new(None),
                exited: AtomicBool::new(false),
                clock: Mutex::new(Instant::now()),
                handshake_timeout: Duration::from_secs(15),
                handshake_poll_interval: Duration::from_millis(100),
                sleep_calls: AtomicUsize::new(0),
                on_sleep: Mutex::new(None),
            }
        }

        pub(crate) fn in_dir(root: &Path) -> Self {
            Self {
                _temp_dir: None,
                update_dir: root.join("updates"),
                handshake_dir: root.join("handshakes"),
                releases_response: Mutex::new(Ok((200, "[]".into()))),
                releases_queue: Mutex::new(VecDeque::new()),
                releases_handler: Mutex::new(None),
                releases_calls: AtomicUsize::new(0),
                default_text_response: Mutex::new(Err("no mock text response configured".into())),
                download_factory: Mutex::new(None),
                open_file_handler: Mutex::new(None),
                remove_failures: Mutex::new(VecDeque::new()),
                task_spawner: Mutex::new(None),
                launch_handler: Mutex::new(None),
                launched_handshakes: Mutex::new(Vec::new()),
                install_type: Mutex::new(InstallType::PortableOrDev),
                detect_install_type_calls: AtomicUsize::new(0),
                opened_urls: Mutex::new(Vec::new()),
                revealed_paths: Mutex::new(Vec::new()),
                local_installer_launches: Mutex::new(Vec::new()),
                local_installer_error: Mutex::new(None),
                exited: AtomicBool::new(false),
                clock: Mutex::new(Instant::now()),
                handshake_timeout: Duration::from_secs(15),
                handshake_poll_interval: Duration::from_millis(100),
                sleep_calls: AtomicUsize::new(0),
                on_sleep: Mutex::new(None),
            }
        }

        pub(crate) fn with_releases(self, response: Result<(u16, String), String>) -> Self {
            *self.releases_response.lock().unwrap() = response;
            self
        }

        pub(crate) fn with_releases_handler<F>(self, handler: F) -> Self
        where
            F: Fn(&str) -> Result<(u16, String), String> + Send + 'static,
        {
            *self.releases_handler.lock().unwrap() = Some(Box::new(handler));
            self
        }

        pub(crate) fn queue_releases(&self, response: Result<(u16, String), String>) {
            self.releases_queue.lock().unwrap().push_back(response);
        }

        pub(crate) fn releases_calls(&self) -> usize {
            self.releases_calls.load(Ordering::Relaxed)
        }

        pub(crate) fn with_install_type(self, install_type: InstallType) -> Self {
            *self.install_type.lock().unwrap() = install_type;
            self
        }

        pub(crate) fn detect_install_type_calls(&self) -> usize {
            self.detect_install_type_calls.load(Ordering::Relaxed)
        }

        pub(crate) fn opened_urls(&self) -> Vec<String> {
            self.opened_urls.lock().unwrap().clone()
        }

        pub(crate) fn revealed_paths(&self) -> Vec<PathBuf> {
            self.revealed_paths.lock().unwrap().clone()
        }

        pub(crate) fn local_installer_launches(&self) -> Vec<PathBuf> {
            self.local_installer_launches.lock().unwrap().clone()
        }

        pub(crate) fn set_local_installer_error(&self, err: Option<String>) {
            *self.local_installer_error.lock().unwrap() = err;
        }

        pub(crate) fn with_default_text(self, response: Result<String, String>) -> Self {
            *self.default_text_response.lock().unwrap() = response;
            self
        }

        pub(crate) fn with_download_bytes(self, bytes: Vec<u8>) -> Self {
            self.with_download_factory(move |_| {
                let len = bytes.len() as u64;
                Ok(DownloadStream {
                    reader: Box::new(Cursor::new(bytes.clone())),
                    total_bytes: Some(len),
                })
            })
        }

        pub(in crate::updater) fn with_download_factory<F>(self, factory: F) -> Self
        where
            F: Fn(&str) -> Result<DownloadStream, String> + Send + 'static,
        {
            *self.download_factory.lock().unwrap() = Some(Box::new(factory));
            self
        }

        pub(crate) fn with_open_file_handler<F>(self, handler: F) -> Self
        where
            F: Fn(&Path) -> std::io::Result<Box<dyn Read + Send>> + Send + 'static,
        {
            *self.open_file_handler.lock().unwrap() = Some(Box::new(handler));
            self
        }

        pub(crate) fn with_task_spawner<F>(self, spawner: F) -> Self
        where
            F: Fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + 'static,
        {
            *self.task_spawner.lock().unwrap() = Some(Box::new(spawner));
            self
        }

        pub(crate) fn with_threaded_spawner(self) -> Self {
            self.with_task_spawner(|name, task| {
                thread::Builder::new()
                    .name(name.into())
                    .spawn(task)
                    .map(|_| ())
            })
        }

        pub(crate) fn with_launch_handler<F>(self, handler: F) -> Self
        where
            F: Fn(&Path, &Path, &Path, u32) -> Result<(), String> + Send + 'static,
        {
            *self.launch_handler.lock().unwrap() = Some(Box::new(handler));
            self
        }

        pub(crate) fn with_on_sleep<F>(self, hook: F) -> Self
        where
            F: Fn(usize, Duration) + Send + 'static,
        {
            *self.on_sleep.lock().unwrap() = Some(Box::new(hook));
            self
        }

        pub(crate) fn queue_remove_failure(&self, reason: impl Into<String>) {
            self.remove_failures
                .lock()
                .unwrap()
                .push_back(reason.into());
        }

        pub(crate) fn launched_handshakes(&self) -> Vec<PathBuf> {
            self.launched_handshakes.lock().unwrap().clone()
        }

        pub(crate) fn exited(&self) -> bool {
            self.exited.load(Ordering::Relaxed)
        }

        pub(crate) fn sleep_calls(&self) -> usize {
            self.sleep_calls.load(Ordering::Relaxed)
        }

        pub(crate) fn update_dir_path(&self) -> &Path {
            &self.update_dir
        }
    }

    impl UpdaterRuntime for TestRuntime {
        fn get_releases(&self, url: &str) -> Result<(u16, String), String> {
            self.releases_calls.fetch_add(1, Ordering::Relaxed);
            if let Some(queued) = self.releases_queue.lock().unwrap().pop_front() {
                return queued;
            }
            let guard = self.releases_handler.lock().unwrap();
            if let Some(handler) = guard.as_ref() {
                return handler(url);
            }
            drop(guard);
            self.releases_response.lock().unwrap().clone()
        }

        fn fetch_text(&self, _url: &str) -> Result<String, String> {
            self.default_text_response.lock().unwrap().clone()
        }

        fn open_download(&self, url: &str) -> Result<DownloadStream, String> {
            let guard = self.download_factory.lock().unwrap();
            match guard.as_ref() {
                Some(factory) => factory(url),
                None => Err("no mock download configured".into()),
            }
        }

        fn spawn_task(
            &self,
            name: &'static str,
            task: Box<dyn FnOnce() + Send>,
        ) -> std::io::Result<()> {
            let guard = self.task_spawner.lock().unwrap();
            match guard.as_ref() {
                Some(spawner) => spawner(name, task),
                None => {
                    drop(guard);
                    task();
                    Ok(())
                }
            }
        }

        fn update_dir(&self) -> PathBuf {
            self.update_dir.clone()
        }

        fn handshake_dir(&self) -> PathBuf {
            self.handshake_dir.clone()
        }

        fn open_file(&self, path: &Path) -> std::io::Result<Box<dyn Read + Send>> {
            let guard = self.open_file_handler.lock().unwrap();
            match guard.as_ref() {
                Some(handler) => handler(path),
                None => Ok(Box::new(std::fs::File::open(path)?)),
            }
        }

        fn remove_file(&self, path: &Path) -> std::io::Result<()> {
            if let Some(err) = self.remove_failures.lock().unwrap().pop_front() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    err,
                ));
            }
            std::fs::remove_file(path)
        }

        fn launch_installer(
            &self,
            installer_path: &Path,
            install_dir: &Path,
            handshake_file: &Path,
            caller_pid: u32,
        ) -> Result<(), String> {
            self.launched_handshakes
                .lock()
                .unwrap()
                .push(handshake_file.to_path_buf());
            let guard = self.launch_handler.lock().unwrap();
            match guard.as_ref() {
                Some(handler) => handler(installer_path, install_dir, handshake_file, caller_pid),
                None => Ok(()),
            }
        }

        fn detect_install_type(&self) -> InstallType {
            self.detect_install_type_calls
                .fetch_add(1, Ordering::Relaxed);
            self.install_type.lock().unwrap().clone()
        }

        fn open_url(&self, url: &str) -> Result<(), String> {
            self.opened_urls.lock().unwrap().push(url.to_string());
            Ok(())
        }

        fn reveal_in_file_manager(&self, path: &Path) -> Result<(), String> {
            self.revealed_paths.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }

        fn launch_local_installer(&self, installer_path: &Path) -> Result<(), String> {
            if let Some(err) = self.local_installer_error.lock().unwrap().clone() {
                return Err(err);
            }
            self.local_installer_launches
                .lock()
                .unwrap()
                .push(installer_path.to_path_buf());
            Ok(())
        }

        fn exit_app(&self) {
            self.exited.store(true, Ordering::Relaxed);
        }

        fn now(&self) -> Instant {
            *self.clock.lock().unwrap()
        }

        fn sleep(&self, duration: Duration) {
            let call_idx = self.sleep_calls.fetch_add(1, Ordering::Relaxed) + 1;
            *self.clock.lock().unwrap() += duration;
            if let Some(hook) = self.on_sleep.lock().unwrap().as_ref() {
                hook(call_idx, duration);
            }
        }

        fn handshake_timeout(&self) -> Duration {
            self.handshake_timeout
        }

        fn handshake_poll_interval(&self) -> Duration {
            self.handshake_poll_interval
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reg_sz_extracts_paths_with_spaces_and_ignores_prefix_collisions() {
        let output = "\
HKEY_LOCAL_MACHINE\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\App_is1
    InstallLocationBackup    REG_SZ    C:\\Wrong Path\\Old
    InstallLocation    REG_SZ    C:\\Program Files\\DevToys\\
";
        assert_eq!(
            parse_reg_sz(output, "InstallLocation"),
            Some(r"C:\Program Files\DevToys\".into())
        );
        assert_eq!(parse_reg_sz(output, "Missing"), None);
    }

    #[test]
    fn parse_windows_proxy_from_single_internet_settings_query() {
        let enabled_output = "\
HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings
    ProxyEnableExtra    REG_DWORD    0x0
    ProxyEnable    REG_DWORD    0x1
    ProxyServer    REG_SZ    http=127.0.0.1:8080;https=127.0.0.1:7897;socks=127.0.0.1:1080
";
        assert_eq!(
            parse_windows_proxy_from_reg_output(enabled_output),
            Some("http://127.0.0.1:7897".into())
        );

        let disabled_output = "\
HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings
    ProxyEnable    REG_DWORD    0x0
    ProxyServer    REG_SZ    127.0.0.1:7897
";
        assert_eq!(parse_windows_proxy_from_reg_output(disabled_output), None);

        // 0x10 must not be mistaken for enabled (0x1) via substring matching
        let bogus_dword_output = "\
HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings
    ProxyEnable    REG_DWORD    0x10
    ProxyServer    REG_SZ    127.0.0.1:7897
";
        assert_eq!(
            parse_windows_proxy_from_reg_output(bogus_dword_output),
            None
        );
    }

    #[test]
    fn proxy_parsing_and_normalization() {
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            normalize_proxy_url("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            normalize_proxy_url("socks5://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            parse_proxy_server_string("http=127.0.0.1:8080;https=127.0.0.1:7897"),
            Some("http://127.0.0.1:7897".into())
        );
        assert_eq!(
            parse_proxy_server_string("127.0.0.1:7897"),
            Some("http://127.0.0.1:7897".into())
        );
        assert_eq!(parse_proxy_server_string(""), None);
    }

    #[cfg(windows)]
    #[test]
    fn registry_query_hides_console_window() {
        let out = output_no_window(
            "reg",
            [
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
                "/v",
                "ProxyEnable",
            ],
        )
        .expect("hidden reg query should run");
        assert!(
            out.status.success() || out.status.code() == Some(1),
            "reg query via CREATE_NO_WINDOW should complete: {:?}",
            out.status
        );
    }
}
