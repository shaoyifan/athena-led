mod led_screen;
mod char_dict;

use std::time::{Duration, Instant};
use anyhow::{Result, Context};
use chrono::Local;
use clap::Parser;
use std::collections::HashMap;
use std::cell::RefCell;
use std::env;
use std::fs;
use reqwest::Client;
use tokio::time;  // 用于 time::sleep()

// ==========================================
// 网速缓存 (用于计算实时网速)
// ==========================================
// Key: 网卡名, Value: (上次RX字节数, 上次TX字节数, 上次记录时间, 平滑后RX速率, 平滑后TX速率, 是否已有效)
thread_local! {
    static NET_SPEED_CACHE: RefCell<HashMap<String, (u64, u64, Instant, f64, f64, bool)>> = RefCell::new(HashMap::new());
}

/// 网速 EMA 平滑窗口（秒），移植自 C 版 monitor.c::net_smoothing_secs
const NET_SMOOTHING_SECS: f64 = 2.0;

/// 网速采样间隔（毫秒）：高频采样喂给 EMA，让平滑更细腻
/// 屏幕刷新仍按 args.seconds 里每秒节流一次，避免点阵数字跳太快
const NET_SAMPLE_MS: u64 = 500;

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
struct Args {
    #[arg(long, default_value = "")]
    status: String,

    #[arg(long, default_value_t = 5)]
    seconds: u64,

    #[arg(long, default_value_t = 5)]
    light_level: u8,

    #[arg(long, default_value = "date timeBlink")]
    option: String,

    #[arg(long, default_value = "abcdefghijklmnopqrstuvwxyz0123456789+-*/=.:：℃")]
    value: String,

    #[arg(long, default_value = "https://www.baidu.com/")]
    url: String,

    #[arg(long, default_value = "4")]
    temp_flag: String,

    /// 网卡名称，用于读取实时网速 (如: wan, eth0, br-lan)
    #[arg(long, default_value = "wan")]
    net_interface: String,
}

fn set_timezone_from_config() -> Result<()> {
    let content = fs::read_to_string("/etc/config/system")
        .context("Failed to read system config")?;

    for line in content.lines() {
        let line = line.trim();

        if line.starts_with("option timezone") {
            if let Some(tz) = line.split('\'').nth(1) {
                if tz == "CST-8" {
                    env::set_var("TZ", "Asia/Shanghai");
                    return Ok(());
                }
            }
        } else if line.starts_with("option zonename") {
            if let Some(zone) = line.split('\'').nth(1) {
                env::set_var("TZ", zone);
                return Ok(());
            }
        }
    }

    env::set_var("TZ", "UTC");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    set_timezone_from_config()?;

    let args = Args::parse();

    let client = Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .context("Failed to create HTTP client")?;

    let mut screen = led_screen::LedScreen::new(581, 582, 585, 586)
        .context("Failed to initialize LED screen")?;

    screen.power(true, args.light_level)
        .context("Failed to power on LED screen")?;

    let status_flag = args.status.split_whitespace()
        .fold(0u8, |acc, item| {
            acc | match item {
                "clock" => 1,
                "medal" => 2,
                "upload" => 4,
                "download" => 8,
                _ => 0,
            }
        });

    // 使用 tokio 信号处理 (如果 Unix 平台)
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sigint = signal(SignalKind::interrupt())?;
        let mut sighup = signal(SignalKind::hangup())?;

        loop {
            tokio::select! {
                _ = sigterm.recv() => {
                    screen.power(false, 0)?;
                    break;
                },

                _ = sigint.recv() => {
                    screen.power(false, 0)?;
                    break;
                },

                _ = sighup.recv() => {
                    screen.power(false, 0)?;
                    break;
                },

                _ = process_options(&mut screen, &args, status_flag, &client) => {},
            }
        }
    }

    #[cfg(not(unix))]
    {
        // 非 Unix 平台直接循环处理
        process_options(&mut screen, &args, status_flag, &client).await?;
    }

    Ok(())
}

// ==========================================
// 网速获取函数 (基于 /sys/class/net/<iface>/statistics/ 驱动层计数, 不受 NSS 旁路影响)
// ==========================================

/// 格式化网速为可读字符串
fn format_bytes_speed(bytes_per_sec: f64) -> String {
    if bytes_per_sec > 1_048_576.0 {
        format!("{:.1}M", bytes_per_sec / 1_048_576.0)
    } else if bytes_per_sec > 1024.0 {
        format!("{:.0}K", bytes_per_sec / 1024.0)
    } else {
        format!("{:.1}K", bytes_per_sec / 1024.0)
    }
}

/// 读取指定网卡的字节数 (rx_bytes, tx_bytes)
/// 数据源: /sys/class/net/<iface>/statistics/{rx_bytes,tx_bytes} (驱动层计数)
/// 相比 /proc/net/dev 不受 NSS 硬件旁路影响, 统计更准确
fn read_net_bytes_for(target_iface: &str) -> (u64, u64) {
    let read_one = |stat: &str| -> Option<u64> {
        let path = format!("/sys/class/net/{}/statistics/{}", target_iface, stat);
        fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
    };
    (read_one("rx_bytes").unwrap_or(0), read_one("tx_bytes").unwrap_or(0))
}

/// EMA 指数移动平均平滑 (移植自 C 版 monitor.c::smooth_rate)
/// current: 上一帧平滑值; sample: 本次原始采样; dt: 距上次采样秒数; seconds: 平滑窗口
fn smooth_rate(current: f64, sample: f64, dt: f64, seconds: f64) -> f64 {
    if seconds <= 0.0 {
        return sample;
    }
    if dt <= 0.0 {
        return current;
    }
    let alpha = 1.0 - (-dt / seconds).exp();
    current + alpha * (sample - current)
}

/// 获取指定网卡的实时网速字符串 (差值法 + EMA 平滑)
/// mode: 0 = 下载 (rx), 1 = 上传 (tx)
fn get_speed_string(mode: u8, target_iface: &str) -> String {
    let (curr_rx, curr_tx) = read_net_bytes_for(target_iface);
    let now = Instant::now();

    NET_SPEED_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();

        // (last_rx, last_tx, last_time, smooth_rx, smooth_tx, valid)
        let (last_rx, last_tx, last_time, smooth_rx, smooth_tx, valid) =
            cache.get(target_iface)
                .map(|e| (e.0, e.1, e.2, e.3, e.4, e.5))
                .unwrap_or((0, 0, now, 0.0, 0.0, false));

        let duration = now.duration_since(last_time).as_secs_f64();
        // 采样窗有效：间隔合理、基准非 0（避免首次 / 计数回绕误算）
        let window_ok = duration >= 0.1 && duration <= 30.0 && last_rx != 0;

        // 各方向独立计算本次原始采样（某方向计数回绕不影响另一方向）
        let s_rx = if window_ok && curr_rx >= last_rx {
            (curr_rx - last_rx) as f64 / duration
        } else { 0.0 };
        let s_tx = if window_ok && curr_tx >= last_tx {
            (curr_tx - last_tx) as f64 / duration
        } else { 0.0 };

        // EMA 平滑：首次有效采样直接采用原始值，之后逐步收敛（与 C 版 net_rates_valid 首帧行为一致）
        let (out_rx, out_tx) = if valid && window_ok {
            (
                smooth_rate(smooth_rx, s_rx, duration, NET_SMOOTHING_SECS),
                smooth_rate(smooth_tx, s_tx, duration, NET_SMOOTHING_SECS),
            )
        } else if window_ok {
            (s_rx, s_tx)
        } else {
            (smooth_rx, smooth_tx)  // 异常/首次：维持上次平滑值（或 0）
        };

        let new_valid = valid || window_ok;
        cache.insert(
            target_iface.to_string(),
            (curr_rx, curr_tx, now, out_rx, out_tx, new_valid),
        );

        let speed = if mode == 0 { out_rx } else { out_tx };
        format_bytes_speed(speed)
    })
}

/// 读取 netfilter conntrack 表的当前活动连接数
/// 数据源: /proc/sys/net/netfilter/nf_conntrack_count (与 OpenWrt 首页状态一致)
/// 注意: 需要内核加载 nf_conntrack 模块；模块未加载时返回 0
fn get_connection_count() -> u32 {
    fs::read_to_string("/proc/sys/net/netfilter/nf_conntrack_count")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

/// 读取 NSS 负载百分比 (如 "99")
/// 优先数据源: /sys/kernel/debug/qca-nss-drv/stats/cpu_load_ubi 第 6 行第 2 列
///   等价于 shell: awk 'NR == 6 { print $2; exit }' /sys/kernel/debug/qca-nss-drv/stats/cpu_load_ubi
/// 若该文件不存在 (qca-nss-drv 未加载 / debugfs 未挂载)，则回退到 NSS 流表:
///   /sys/bus/platform/devices/39000000.nss/flow_stats
///   仅当 /sys/module/nss_wifi_drv/parameters/wlan 读出且非 0 时 NSS 启用
///   读取 nss_ipv4 nss_ipv6 nss_total nss_limit，百分比 = nss_total * 100 / nss_limit (整数取整)
/// 读不到时返回 None
fn get_nss_load() -> Option<String> {
    // 1) 优先: cpu_load_ubi
    if let Some(v) = read_cpu_load_ubi() {
        return Some(v);
    }

    // 2) 回退: NSS 流表 (nss_wifi_drv 启用时)
    if let Some(wlan) = fs::read_to_string("/sys/module/nss_wifi_drv/parameters/wlan")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        if wlan != 0 {
            if let Some(pct) = read_nss_flow_pct() {
                return Some(pct);
            }
        }
    }

    None
}

/// cpu_load_ubi 第 6 行第 2 列 (NSS 整体 CPU 负载百分比)
fn read_cpu_load_ubi() -> Option<String> {
    fs::read_to_string("/sys/kernel/debug/qca-nss-drv/stats/cpu_load_ubi")
        .ok()
        .and_then(|s| {
            s.lines()
                .nth(5)                              // NR == 6 (0 起始)
                .and_then(|l| l.split_whitespace().nth(1))  // $2
                .map(|v| v.to_string())
        })
}

/// NSS 流表: nss_total / nss_limit 转化为整数百分比
fn read_nss_flow_pct() -> Option<String> {
    let s = fs::read_to_string("/sys/bus/platform/devices/39000000.nss/flow_stats").ok()?;
    let mut it = s.split_whitespace();
    let _ipv4 = it.next()?;          // nss_ipv4 (未使用)
    let _ipv6 = it.next()?;          // nss_ipv6 (未使用)
    let total = it.next()?;          // nss_total
    let limit = it.next()?;          // nss_limit
    let total: u64 = total.parse().ok()?;
    let limit: u64 = limit.parse().ok()?;
    if limit == 0 {
        return None; // 防止除零
    }
    Some((total * 100 / limit).to_string())
}

async fn process_options(
    screen: &mut led_screen::LedScreen,
    args: &Args,
    status: u8,
    client: &Client,
) -> Result<()> {

    for option in args.option.split_whitespace() {
        match option {

            "date" => {
                let time = Local::now().format("%m-%d").to_string();

                screen.write_data(&time, status)?;

                time::sleep(Duration::from_secs(args.seconds)).await;
            }

            "time" => {
                let time = Local::now().format("%H:%M").to_string();

                screen.write_data(&time, status)?;

                time::sleep(Duration::from_secs(args.seconds)).await;
            }

            "timeBlink" => {
                let start = Instant::now();

                let mut time_flag = false;

                while start.elapsed() < Duration::from_secs(args.seconds) {

                    let mut time = Local::now()
                        .format("%H:%M")
                        .to_string();

                    if time_flag {
                        time = time.replace(':', "  ");
                    }

                    screen.write_data(&time, status)?;

                    time_flag = !time_flag;

                    time::sleep(Duration::from_secs(1)).await;
                }
            }

            "temp" => {
                if let Some(temp) = get_temp(&args.temp_flag)? {

                    screen.write_data(&temp, status)?;

                    time::sleep(Duration::from_secs(args.seconds)).await;
                }
            }

            "upload" => {
                // 上传网速：500ms 采样喂 EMA，每秒写屏一次（屏幕读数不跳太快）
                let start = Instant::now();
                let mut last_display = start;
                let mut first = true;
                while start.elapsed() < Duration::from_secs(args.seconds) {
                    let speed = get_speed_string(1, &args.net_interface);
                    if first || last_display.elapsed() >= Duration::from_secs(1) {
                        // 保留用户配置的侧边指示灯，并点亮上传指示灯 (bit 4)
                        screen.write_data(&speed, status | 4)?;
                        last_display = Instant::now();
                        first = false;
                    }
                    time::sleep(Duration::from_millis(NET_SAMPLE_MS)).await;
                }
            }

            "download" => {
                // 下载网速：500ms 采样喂 EMA，每秒写屏一次（屏幕读数不跳太快）
                let start = Instant::now();
                let mut last_display = start;
                let mut first = true;
                while start.elapsed() < Duration::from_secs(args.seconds) {
                    let speed = get_speed_string(0, &args.net_interface);
                    if first || last_display.elapsed() >= Duration::from_secs(1) {
                        // 保留用户配置的侧边指示灯，并点亮下载指示灯 (bit 8)
                        screen.write_data(&speed, status | 8)?;
                        last_display = Instant::now();
                        first = false;
                    }
                    time::sleep(Duration::from_millis(NET_SAMPLE_MS)).await;
                }
            }

            "connection" => {
                // 实时显示当前 TCP 总连接数（每 1 秒刷新一次）
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(args.seconds) {
                    let count = get_connection_count();
                    let text = format!("# {}", count);  // 显示为 #123 (# 不受 to_uppercase 影响)
                    screen.write_data(&text, status)?;
                    time::sleep(Duration::from_secs(1)).await;
                }
            }

            "nss" => {
                // 实时显示 NSS 负载 ▶99% （每 1 秒刷新一次）
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(args.seconds) {
                    let text = match get_nss_load() {
                        Some(v) => format!("▶ {}%", v.trim_end_matches('%')),  // ▶99% (cpu_load_ubi 或流表百分比, 统一补 %)
                        None => "▶ --".to_string(),              // qca-nss-drv 未加载 / debugfs 未挂载
                    };
                    screen.write_data(&text, status)?;
                    time::sleep(Duration::from_secs(1)).await;
                }
            }

            "string" => {
                screen.write_data(&args.value, status)?;
                time::sleep(Duration::from_secs(args.seconds)).await;
            }

            "getByUrl" => {

                if let Ok(resp) = client.get(&args.url).send().await {

                    if let Ok(text) = resp.text().await {

                        screen.write_data(&text, status)?;

                        time::sleep(Duration::from_secs(args.seconds)).await;
                    }
                }
            }

            _ => {}
        }
    }

    Ok(())
}

fn get_temp(temp_flags: &str) -> Result<Option<String>> {

    let mut result = String::new();

    // 解析 UCI MultiValue: 空格分隔的 token
    //  0~6 → /sys/class/thermal/thermal_zone{N}/temp
    //  7   → WiFi 5.8G  (ieee80211 phy0)   ← ipq60xx 三频机型
    //  8   → WiFi 2.4G  (ieee80211 phy1)
    //  9   → WiFi 5.2G  (ieee80211 phy2)
    //  ipq60xx / ipq8074 / mt76 等 SoC 的常见布局都能匹配
    for token in temp_flags.split_whitespace() {
        let temp_celsius = match token {
            "7" => read_wifi_temp(0),
            "8" => read_wifi_temp(1),
            "9" => read_wifi_temp(2),
            n => {
                if let Ok(idx) = n.parse::<u32>() {
                    if idx <= 6 {
                        let path =
                            format!("/sys/class/thermal/thermal_zone{}/temp", idx);
                        read_temp_celsius(&path)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        };

        if let Some(c) = temp_celsius {

            if !result.is_empty() {
                result.push(' ');
            }

            result.push_str(
                &format!("{:.1}℃", c)
            );
        }
    }

    Ok(
        if result.is_empty() {
            None
        } else {
            Some(result)
        }
    )
}

/// 读取 `/sys/.../temp*_input` (毫摄氏度) 并换算为摄氏度
fn read_temp_celsius(path: &str) -> Option<f64> {
    let s = fs::read_to_string(path).ok()?;
    let raw = s.trim().parse::<f64>().ok()?;
    Some(raw / 1000.0)
}

/// 读取指定 phy 的 WiFi 芯片温度
/// 取 /sys/class/ieee80211/phy{N}/ 下第一个 hwmon* 子目录里的 temp1_input
fn read_wifi_temp(phy_idx: usize) -> Option<f64> {
    let phy_dir = format!("/sys/class/ieee80211/phy{}", phy_idx);
    let entries = fs::read_dir(&phy_dir).ok()?;

    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with("hwmon") && e.path().is_dir() {
            return read_temp_celsius(
                &e.path().join("temp1_input").to_string_lossy()
            );
        }
    }
    None
}