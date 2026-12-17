# 更新记录

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [语义化版本](https://semver.org/lang/zh-CN/)。

## [1.0.2] - 2026-12-17

### 变更

- 数字字体换回 Binance PLEX（替代 1.0.0 起使用的 JetBrains Mono）。

## [1.0.1] - 2026-12-17

### 变更

- 依赖全部升级到最新版：egui/eframe 0.33 → 0.38，windows 0.62 → 0.101，ureq 3.6，chrono 0.4.46，serde_json 1.0.157。
- 发布流程改用 Node 24 版本的 Action（checkout v7、action-gh-release v3），消除 Node 20 弃用警告。
- 新增 Dependabot：每周自动检查 Action 和 Rust 依赖的更新。

## [1.0.0] - 2026-12-17

第一个公开版本。

### 功能

- 多源测时：NTP（阿里云、腾讯、Cloudflare、微软）和 HTTPS 时间接口（币安合约/现货、OKX、Bybit）并行测量，按往返延迟补偿；只采用延迟接近最快源的结果，再取中位数。
- 开机自动对时：第一次打开软件就注册系统计划任务（SYSTEM 身份），开机、睡眠唤醒后和每 5 分钟对时一次，偏差超过 5 毫秒就校正。
- 命令行：`--sync`、`--check`、`--install [分钟] [--threshold 毫秒]`、`--uninstall`，对时记录写入 exe 同目录的 `time_sync.log`。
- 表盘界面：24 小时制多时区表盘，实时显示网络时间和偏差，一键手动同步，time.is 验证。
- 设置对话框：开关开机自动对时、改间隔和门槛、换壁纸、暗色遮罩、检查更新。
- 检查更新：查询 GitHub Releases 的最新版本，有新版时提示。
- 倒计时闹钟：15/45/90 分钟和自定义时长。

[1.0.2]: https://github.com/Ray7Hwang/WindowsTimeSync/releases/tag/v1.0.2
[1.0.1]: https://github.com/Ray7Hwang/WindowsTimeSync/releases/tag/v1.0.1
[1.0.0]: https://github.com/Ray7Hwang/WindowsTimeSync/releases/tag/v1.0.0
