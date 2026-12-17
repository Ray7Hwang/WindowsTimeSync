# WindowsTimeSync

Windows 时间同步工具，用 Rust + egui 编写。同时向多个 NTP 服务器和 HTTPS 时间接口测时，扣除网络延迟后取中位数，按需校正系统时间；开机后在后台自动对时，不用一直开着界面。

A Windows time-sync tool written in Rust + egui. It measures the clock offset against several NTP servers and HTTPS time APIs, compensates for network latency, and corrects the system clock — automatically in the background via a scheduled task.

![主界面](docs/main.png)

## 功能

- **多源测时**：NTP（阿里云、腾讯、Cloudflare、微软）+ HTTPS 接口（币安合约/现货、OKX、Bybit）并行测量。只采用延迟接近最快源的结果，再取中位数，网络抖动时不会校正过头。
- **NTP 被挡也能用**：代理、TUN 模式或公司网络挡住 UDP 123 时，自动改用 HTTPS 时间源，误差约 ±30 毫秒。
- **开机自动对时**：第一次打开软件就会注册一个系统计划任务（以 SYSTEM 身份运行），开机、睡眠唤醒后和每 5 分钟各对时一次，偏差超过 5 毫秒就校正。不改 Windows 自带时间服务的任何设置。
- **表盘界面**：24 小时制多时区表盘（北京、纽约、伦敦），实时显示网络时间和偏差，可一键手动同步。
- **设置**（左下角按钮）：开关开机自动对时、改对时间隔和门槛、换壁纸、调暗色遮罩、检查更新。
- **小闹钟**：15/45/90 分钟和自定义倒计时。

## 下载和使用

1. 到 [Releases](https://github.com/Ray7Hwang/WindowsTimeSync/releases) 下载 `WindowsTimeSync.exe`，放到一个固定的文件夹（例如 `D:\Tools\WindowsTimeSync\`）。
2. 双击打开。第一次打开会弹一次管理员确认（注册开机自动对时需要），点“是”即可。之后不开界面也会在后台自动对时。
3. 左下角“设置”里可以关掉开机自动对时、改间隔和门槛、换壁纸。

> 计划任务记住的是 exe 的位置。把 exe 挪到别的文件夹后重新打开一次，软件会自动按新位置重新注册。

设置（`settings.json`）和对时日志（`time_sync.log`）都在 exe 同一个文件夹里；删掉整个文件夹前，先在设置里关掉开机自动对时，或运行 `WindowsTimeSync.exe --uninstall`。

## 命令行

```text
WindowsTimeSync.exe                                   打开界面
WindowsTimeSync.exe --sync [--threshold 毫秒]          测量偏差并校正系统时间（需要管理员）
WindowsTimeSync.exe --check                           只测量偏差，不改时间
WindowsTimeSync.exe --install [分钟] [--threshold 毫秒] 注册计划任务（默认每 5 分钟、超过 5 毫秒校正）
WindowsTimeSync.exe --uninstall                       删除计划任务
```

日志示例：

```text
2026-12-17 15:16:03.193 sync skip(<=5ms) offset=-3ms err=±31ms used=4/4 sources=[binance-fapi:-3/62 binance-spot:-4/63 bybit:-3/65 okx:+1/74]
```

`offset` 是网络时间减本地时间（负数表示本地快了），`sources` 里每项是“偏差/往返延迟”，单位毫秒。

## 换壁纸

在设置里点“选择图片…”（支持 PNG、JPG）。也可以把 `sky_bg.png` 或 `sky_bg.jpg` 放到 exe 旁边，软件会自动换上（修改图片后 2 秒内生效）。

## 从源码编译

需要 Rust 1.88 以上。

```bash
cargo build --release
# 产物：target/release/WindowsTimeSync.exe
```

发布新版本：改 `Cargo.toml` 的 `version`，然后推送同名标签（如 `git tag v1.0.0 && git push origin v1.0.0`），GitHub Actions 会自动编译并发布到 Releases，软件里的“检查更新”就能看到。

## 更新记录

见 [CHANGELOG.md](CHANGELOG.md)。

## 许可证

代码采用 MIT 或 Apache-2.0 双许可，任选其一，见 [LICENSE-MIT](LICENSE-MIT) 和 [LICENSE-APACHE](LICENSE-APACHE)。

内置字体：[Noto Sans SC](https://fonts.google.com/noto/specimen/Noto+Sans+SC) 和 [JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)，均采用 SIL Open Font License 1.1，见 `assets/fonts/`。
