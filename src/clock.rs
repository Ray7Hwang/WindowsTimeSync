//! 无界面的测时、对时、日志和自启动安装（GUI 和命令行共用）
//!
//! 测时：NTP（UDP 123，四时间戳算偏差）+ 几个 HTTPS 时间接口（复用连接，
//! 用往返延迟的一半补偿）。每个源取延迟最小的一次，再对所有源的偏差取中位数。
//! 对时：按“偏差”修正系统时间（设置前一刻的本地时间 + 偏差），不用测量时刻的绝对时间。

use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use std::io::Write;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// 偏差小于这个值不改系统时间（避免无意义的写入）
pub const MIN_ADJUST_MS: i64 = 5;
/// 计划任务名
pub const TASK_NAME: &str = "WindowsTimeSync";
/// 改名前用过的计划任务名：注册/删除时顺手清掉，避免两个任务同时对时
const LEGACY_TASK_NAMES: &[&str] = &["win_time_sync"];
/// 默认对时间隔（分钟）
pub const DEFAULT_INTERVAL_MIN: u32 = 5;

/// 单个时间源的测量结果
#[derive(Clone, Debug)]
pub struct Sample {
    pub source: &'static str,
    /// 网络时间 - 本地时间（毫秒），正数表示本地慢了
    pub offset_ms: i64,
    /// 往返延迟（毫秒），误差上限约为它的一半
    pub rtt_ms: i64,
}

/// 汇总后的测量结果
#[derive(Clone, Debug)]
pub struct Measurement {
    pub offset_ms: i64,
    /// 估计误差（毫秒）
    pub err_ms: i64,
    /// 参与取中位数的源个数（延迟过大的不算）
    pub used: usize,
    pub samples: Vec<Sample>,
    pub failures: Vec<String>,
}

impl Measurement {
    pub fn summary(&self) -> String {
        let ok: Vec<String> = self
            .samples
            .iter()
            .map(|s| format!("{}:{:+}/{}", s.source, s.offset_ms, s.rtt_ms))
            .collect();
        let mut line = format!(
            "offset={:+}ms err=±{}ms used={}/{} sources=[{}]",
            self.offset_ms,
            self.err_ms,
            self.used,
            self.samples.len(),
            ok.join(" ")
        );
        if !self.failures.is_empty() {
            line.push_str(&format!(" failed=[{}]", self.failures.join(" ")));
        }
        line
    }
}

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

// ─────────────────────────────────────────────────────────────────────────────
// HTTPS 时间源
// ─────────────────────────────────────────────────────────────────────────────

struct HttpSource {
    name: &'static str,
    url: &'static str,
    /// 从响应 JSON 里取出 Unix 毫秒时间戳（f64，可带小数）
    parse: fn(&serde_json::Value) -> Option<f64>,
}

const HTTP_SOURCES: &[HttpSource] = &[
    HttpSource {
        name: "binance-fapi",
        url: "https://fapi.binance.com/fapi/v1/time",
        parse: |j| j["serverTime"].as_f64(),
    },
    HttpSource {
        name: "binance-spot",
        url: "https://api.binance.com/api/v3/time",
        parse: |j| j["serverTime"].as_f64(),
    },
    HttpSource {
        name: "okx",
        url: "https://www.okx.com/api/v5/public/time",
        parse: |j| j["data"][0]["ts"].as_str()?.parse::<f64>().ok(),
    },
    HttpSource {
        name: "bybit",
        url: "https://api.bybit.com/v5/market/time",
        parse: |j| Some(j["result"]["timeMicro"].as_str()?.parse::<f64>().ok()? / 1000.0),
    },
];

fn now_ms_f64() -> f64 {
    Utc::now().timestamp_nanos_opt().unwrap_or(0) as f64 / 1e6
}

/// 先请求一次建立 TLS 连接（不计），再在复用的连接上测 `samples` 次，取延迟最小的一次
fn measure_http(src: &HttpSource, samples: usize) -> Result<Sample, BoxErr> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();

    let fetch = |agent: &ureq::Agent| -> Result<(f64, f64, f64), BoxErr> {
        let t1 = now_ms_f64();
        let start = Instant::now();
        let body = agent.get(src.url).call()?.body_mut().read_to_string()?;
        let rtt = start.elapsed().as_secs_f64() * 1000.0;
        let json: serde_json::Value = serde_json::from_str(&body)?;
        let server = (src.parse)(&json).ok_or("响应里没有时间字段")?;
        Ok((t1, rtt, server))
    };

    fetch(&agent)?; // 预热
    let mut best: Option<(f64, f64)> = None; // (offset, rtt)
    for _ in 0..samples.max(1) {
        if let Ok((t1, rtt, server)) = fetch(&agent) {
            let offset = server - (t1 + rtt / 2.0);
            if best.is_none_or(|(_, r)| rtt < r) {
                best = Some((offset, rtt));
            }
        }
    }
    let (offset, rtt) = best.ok_or("全部请求失败")?;
    Ok(Sample {
        source: src.name,
        offset_ms: offset.round() as i64,
        rtt_ms: rtt.round() as i64,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// NTP 时间源
// ─────────────────────────────────────────────────────────────────────────────

const NTP_SERVERS: &[(&str, &str)] = &[
    ("ntp-aliyun", "ntp.aliyun.com:123"),
    ("ntp-tencent", "ntp.tencent.com:123"),
    ("ntp-cloudflare", "time.cloudflare.com:123"),
    ("ntp-windows", "time.windows.com:123"),
];

fn ntp_ts_to_ms(b: &[u8]) -> f64 {
    let secs = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64;
    let frac = u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as f64 / 4294967296.0;
    (secs - 2208988800.0 + frac) * 1000.0
}

fn measure_ntp(name: &'static str, server: &str, samples: usize) -> Result<Sample, BoxErr> {
    use std::net::{ToSocketAddrs, UdpSocket};
    let addr = server.to_socket_addrs()?.next().ok_or("DNS 解析失败")?;
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_read_timeout(Some(Duration::from_millis(1500)))?;
    socket.connect(addr)?;

    let mut best: Option<(f64, f64)> = None;
    let mut last_err: Option<BoxErr> = None;
    for _ in 0..samples.max(1) {
        let mut req = [0u8; 48];
        req[0] = 0x23; // LI=0, VN=4, Mode=3 (client)
        let t1 = now_ms_f64();
        let start = Instant::now();
        let mut resp = [0u8; 48];
        let r = socket.send(&req).and_then(|_| socket.recv(&mut resp));
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        match r {
            Ok(n) if n >= 48 && resp[1] != 0 => {
                let t4 = t1 + elapsed;
                let t2 = ntp_ts_to_ms(&resp[32..40]);
                let t3 = ntp_ts_to_ms(&resp[40..48]);
                let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
                let rtt = (t4 - t1) - (t3 - t2);
                if best.is_none_or(|(_, r)| rtt < r) {
                    best = Some((offset, rtt));
                }
            }
            Ok(_) => last_err = Some("无效响应".into()),
            Err(e) => {
                last_err = Some(e.into());
                break; // 超时就不再重试，NTP 被挡时尽快结束
            }
        }
    }
    let (offset, rtt) = best.ok_or_else(|| last_err.unwrap_or_else(|| "无响应".into()))?;
    Ok(Sample {
        source: name,
        offset_ms: offset.round() as i64,
        rtt_ms: rtt.round().max(0.0) as i64,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// 汇总
// ─────────────────────────────────────────────────────────────────────────────

/// 并行测量所有时间源。`samples` 是每个源的测量次数（GUI 定时查询用 1，对时用 3）
pub fn measure(samples: usize) -> Result<Measurement, BoxErr> {
    let (tx, rx) = mpsc::channel::<(&'static str, Result<Sample, String>)>();
    let mut n = 0;
    for src in HTTP_SOURCES {
        let tx = tx.clone();
        n += 1;
        thread::spawn(move || {
            let _ = tx.send((src.name, measure_http(src, samples).map_err(|e| e.to_string())));
        });
    }
    for &(name, server) in NTP_SERVERS {
        let tx = tx.clone();
        n += 1;
        thread::spawn(move || {
            let _ = tx.send((name, measure_ntp(name, server, samples).map_err(|e| e.to_string())));
        });
    }
    drop(tx);

    let deadline = Instant::now() + Duration::from_secs(12);
    let mut samples_ok = Vec::new();
    let mut failures = Vec::new();
    for _ in 0..n {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok((_, Ok(s))) => samples_ok.push(s),
            Ok((name, Err(_))) => failures.push(name.to_string()),
            Err(_) => break,
        }
    }
    aggregate(samples_ok, failures)
}

fn aggregate(mut samples: Vec<Sample>, failures: Vec<String>) -> Result<Measurement, BoxErr> {
    if samples.is_empty() {
        return Err(format!("所有时间源都失败: {}", failures.join(", ")).into());
    }
    samples.sort_by_key(|s| s.offset_ms);
    let median = samples[samples.len() / 2].offset_ms;
    // 去掉离中位数超过 1 秒的异常源（服务器自己时间不准）
    let sane: Vec<&Sample> = samples
        .iter()
        .filter(|s| (s.offset_ms - median).abs() <= 1000)
        .collect();
    // 只用延迟接近最快源的结果：网络抖动时延迟大的样本来回不对称，
    // 按 RTT/2 补偿会偏几十毫秒（12-17 15:06 实测三个源 RTT 235ms，偏了约 85ms）
    let min_rtt = sane.iter().map(|s| s.rtt_ms).min().unwrap_or(0);
    let rtt_cutoff = min_rtt * 3 / 2 + 10;
    let good: Vec<&Sample> = sane.into_iter().filter(|s| s.rtt_ms <= rtt_cutoff).collect();
    let mut offsets: Vec<i64> = good.iter().map(|s| s.offset_ms).collect();
    offsets.sort();
    let mid = offsets.len() / 2;
    let offset_ms = if offsets.len() % 2 == 0 {
        (offsets[mid - 1] + offsets[mid]) / 2
    } else {
        offsets[mid]
    };
    let err_ms = good.iter().map(|s| s.rtt_ms / 2).min().unwrap_or(0).max(1);
    let used = good.len();
    samples.sort_by_key(|s| s.rtt_ms);
    Ok(Measurement {
        offset_ms,
        err_ms,
        used,
        samples,
        failures,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// 设置系统时间
// ─────────────────────────────────────────────────────────────────────────────

/// 把系统时间调整 `offset_ms` 毫秒（以调用这一刻的时间为基准）
pub fn adjust_system_time(offset_ms: i64) -> windows::core::Result<DateTime<Local>> {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::SystemInformation::SetSystemTime;
    let t = Utc::now() + chrono::Duration::milliseconds(offset_ms);
    let st = SYSTEMTIME {
        wYear: t.year() as u16,
        wMonth: t.month() as u16,
        wDay: t.day() as u16,
        wHour: t.hour() as u16,
        wMinute: t.minute() as u16,
        wSecond: t.second() as u16,
        wMilliseconds: t.timestamp_subsec_millis() as u16,
        ..Default::default()
    };
    unsafe { SetSystemTime(&st)? };
    Ok(t.with_timezone(&Local))
}

// ─────────────────────────────────────────────────────────────────────────────
// 日志（exe 同目录 time_sync.log，超过 1 MB 轮换为 .old）
// ─────────────────────────────────────────────────────────────────────────────

/// exe 所在目录（日志、设置都放这里）
pub fn exe_dir() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default()
}

pub fn log_path() -> std::path::PathBuf {
    exe_dir().join("time_sync.log")
}

/// 日志里最后一条自动对时记录（sync 开头的行），给界面显示
pub fn last_sync_line() -> Option<String> {
    let text = std::fs::read_to_string(log_path()).ok()?;
    text.lines()
        .rev()
        .find(|l| l.get(24..).is_some_and(|r| r.starts_with("sync ")))
        .map(str::to_string)
}

pub fn log(line: &str) {
    let path = log_path();
    if std::fs::metadata(&path).map(|m| m.len() > 1_000_000).unwrap_or(false) {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }
    let text = format!("{} {}\n", Local::now().format("%Y-%m-%d %H:%M:%S%.3f"), line);
    print!("{text}");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(text.as_bytes());
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 命令行
// ─────────────────────────────────────────────────────────────────────────────

/// 处理命令行参数；返回 Some(退出码) 表示已按命令行模式处理完，None 表示启动界面
pub fn run_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first()?.as_str();
    let code = match cmd {
        "--sync" => cli_sync(true, threshold_arg(&args)),
        "--check" => cli_sync(false, None),
        "--install" => {
            let minutes = args
                .get(1)
                .and_then(|s| s.parse().ok())
                .filter(|m| (1..=1440).contains(m))
                .unwrap_or(DEFAULT_INTERVAL_MIN);
            install(minutes, threshold_arg(&args))
        }
        "--uninstall" => uninstall(),
        _ => {
            println!(
                "用法: WindowsTimeSync.exe [--sync [--threshold 毫秒] | --check | --install [分钟] [--threshold 毫秒] | --uninstall]\n\
                 \x20 不带参数    打开界面\n\
                 \x20 --sync      测量偏差并校正系统时间（需要管理员或 SYSTEM）\n\
                 \x20 --check     只测量偏差，不改时间\n\
                 \x20 --install   注册计划任务：开机、睡眠唤醒、每 N 分钟（默认 {DEFAULT_INTERVAL_MIN}）以 SYSTEM 运行 --sync\n\
                 \x20 --threshold 偏差超过多少毫秒才校正（默认 {MIN_ADJUST_MS}）\n\
                 \x20 --uninstall 删除计划任务\n\
                 日志: {}",
                log_path().display()
            );
            2
        }
    };
    Some(code)
}

/// 读取 `--threshold N`（毫秒，0～10000）
fn threshold_arg(args: &[String]) -> Option<i64> {
    let i = args.iter().position(|a| a == "--threshold")?;
    args.get(i + 1)?.parse().ok().filter(|n| (0..=10_000).contains(n))
}

/// `threshold`：偏差超过这么多毫秒才校正；None 时用 MIN_ADJUST_MS
fn cli_sync(apply: bool, threshold: Option<i64>) -> i32 {
    let m = match measure(5) {
        Ok(m) => m,
        Err(e) => {
            log(&format!("{} FAIL {e}", if apply { "sync" } else { "check" }));
            return 1;
        }
    };
    if !apply {
        log(&format!("check {}", m.summary()));
        return 0;
    }
    let threshold = threshold.unwrap_or(MIN_ADJUST_MS);
    if m.offset_ms.abs() <= threshold {
        log(&format!("sync skip(<={threshold}ms) {}", m.summary()));
        return 0;
    }
    match adjust_system_time(m.offset_ms) {
        Ok(_) => {
            log(&format!("sync SET {}", m.summary()));
            0
        }
        Err(e) => {
            log(&format!("sync SET-FAIL({e}) {}", m.summary()));
            1
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 计划任务（以 SYSTEM 运行，不改 Windows 时间服务的任何设置）
// ─────────────────────────────────────────────────────────────────────────────

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn task_xml(exe: &str, minutes: u32, sync_args: &str) -> String {
    let start = Local::now().format("%Y-%m-%dT%H:%M:00");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>WindowsTimeSync：开机、睡眠唤醒后和每 {minutes} 分钟用 NTP/HTTPS 时间源校正系统时间。日志在 exe 同目录 time_sync.log。</Description>
  </RegistrationInfo>
  <Triggers>
    <BootTrigger>
      <Enabled>true</Enabled>
      <Delay>PT1M</Delay>
    </BootTrigger>
    <TimeTrigger>
      <StartBoundary>{start}</StartBoundary>
      <Enabled>true</Enabled>
      <Repetition>
        <Interval>PT{minutes}M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
    </TimeTrigger>
    <EventTrigger>
      <Enabled>true</Enabled>
      <Subscription>&lt;QueryList&gt;&lt;Query Id="0" Path="System"&gt;&lt;Select Path="System"&gt;*[System[Provider[@Name='Microsoft-Windows-Power-Troubleshooter'] and EventID=1]]&lt;/Select&gt;&lt;/Query&gt;&lt;/QueryList&gt;</Subscription>
      <Delay>PT30S</Delay>
    </EventTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>S-1-5-18</UserId>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT2M</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{sync_args}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        exe = xml_escape(exe)
    )
}

/// 按控制台代码页（中文系统是 GBK）解码命令输出
fn decode_oem(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
    if bytes.is_empty() {
        return String::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    unsafe {
        let n = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; n as usize];
        MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut buf));
        String::from_utf16_lossy(&buf)
    }
}

/// 运行 schtasks，返回 (是否成功, 输出)
fn schtasks(args: &[&str]) -> (bool, String) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000; // 从界面调用时不闪黑框
    match std::process::Command::new("schtasks")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(o) => (
            o.status.success(),
            format!("{}{}", decode_oem(&o.stdout), decode_oem(&o.stderr))
                .trim()
                .to_string(),
        ),
        Err(e) => (false, e.to_string()),
    }
}

/// 注册计划任务；不是管理员时弹 UAC 以管理员身份重跑自己。返回 0 表示成功
pub fn install(minutes: u32, threshold: Option<i64>) -> i32 {
    let sync_args = match threshold {
        Some(t) => format!("--sync --threshold {t}"),
        None => "--sync".to_string(),
    };
    if !crate::is_admin() {
        let m = minutes.to_string();
        let t = threshold.map(|t| t.to_string());
        let mut args = vec!["--install", m.as_str()];
        if let Some(t) = &t {
            args.extend(["--threshold", t.as_str()]);
        }
        return relaunch_elevated(&args);
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p.display().to_string(),
        Err(e) => {
            log(&format!("install FAIL 找不到 exe 路径: {e}"));
            return 1;
        }
    };
    let xml_path = std::env::temp_dir().join("WindowsTimeSync_task.xml");
    // schtasks /XML 要 UTF-16 LE + BOM
    let mut bytes = vec![0xFF, 0xFE];
    for u in task_xml(&exe, minutes, &sync_args).encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if let Err(e) = std::fs::write(&xml_path, bytes) {
        log(&format!("install FAIL 写临时文件: {e}"));
        return 1;
    }
    let xml = xml_path.display().to_string();
    let (ok, out) = schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &xml, "/F"]);
    let _ = std::fs::remove_file(&xml_path);
    if !ok {
        log(&format!("install FAIL schtasks: {out}"));
        return 1;
    }
    remove_legacy_tasks();
    let _ = schtasks(&["/Run", "/TN", TASK_NAME]);
    // 记进设置，界面据此判断任务已是最新，不再重复注册
    let mut st = crate::settings::Settings::load();
    st.autostart = true;
    st.interval_min = minutes;
    st.threshold_ms = threshold.unwrap_or(MIN_ADJUST_MS);
    st.installed_task = Some(st.task_signature());
    let _ = st.save();
    log(&format!(
        "install OK 计划任务 {TASK_NAME}：开机+唤醒+每 {minutes} 分钟，SYSTEM 运行 {exe} {sync_args}"
    ));
    0
}

/// 删除改名前的旧计划任务（不存在就忽略）
fn remove_legacy_tasks() {
    for name in LEGACY_TASK_NAMES {
        if schtasks(&["/Delete", "/TN", name, "/F"]).0 {
            log(&format!("removed legacy task {name}"));
        }
    }
}

/// 删除计划任务；不是管理员时弹 UAC。返回 0 表示成功
pub fn uninstall() -> i32 {
    if !crate::is_admin() {
        return relaunch_elevated(&["--uninstall"]);
    }
    remove_legacy_tasks();
    let (ok, out) = schtasks(&["/Delete", "/TN", TASK_NAME, "/F"]);
    let mut st = crate::settings::Settings::load();
    st.autostart = false;
    st.installed_task = None;
    let _ = st.save();
    log(&format!("uninstall {} {out}", if ok { "OK" } else { "FAIL" }));
    if ok { 0 } else { 1 }
}

/// 以管理员身份重新运行自己（弹 UAC），等它结束并返回它的退出码
fn relaunch_elevated(args: &[&str]) -> i32 {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PCWSTR, w};

    let Ok(exe) = std::env::current_exe() else {
        return 1;
    };
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(args.join(" "));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            log(&format!("{} FAIL 未取得管理员权限: {e}", args[0]));
            return 1;
        }
        let mut code = 1u32;
        if !info.hProcess.is_invalid() {
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
        }
        println!("管理员进程已结束，退出码 {code}，详情见 {}", log_path().display());
        code as i32
    }
}
