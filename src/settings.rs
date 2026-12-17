//! 用户设置：保存在 exe 同目录的 settings.json（便携，删掉 exe 文件夹就清干净）

use crate::clock;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 开机自动对时（计划任务），默认开启：打开过一次软件就会自动注册
    pub autostart: bool,
    /// 对时间隔（分钟）
    pub interval_min: u32,
    /// 偏差超过多少毫秒才校正
    pub threshold_ms: i64,
    /// 自定义壁纸路径；None 时用 exe 同目录的 sky_bg.* 或内置壁纸
    pub wallpaper: Option<String>,
    /// 壁纸上的暗色遮罩浓度（0～230），越大文字越清楚
    pub dim: u8,
    /// 启动时自动检查更新
    pub check_update: bool,
    /// 已注册的计划任务签名（exe 路径 | 间隔 | 门槛），和当前不一致时重新注册
    pub installed_task: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            autostart: true,
            interval_min: clock::DEFAULT_INTERVAL_MIN,
            threshold_ms: clock::MIN_ADJUST_MS,
            wallpaper: None,
            dim: 155,
            check_update: true,
            installed_task: None,
        }
    }
}

impl Settings {
    pub fn path() -> PathBuf {
        clock::exe_dir().join("settings.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(Self::path(), text).map_err(|e| format!("保存设置失败: {e}"))
    }

    /// 当前设置对应的计划任务签名
    pub fn task_signature(&self) -> String {
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        format!("{exe}|{}|{}", self.interval_min, self.threshold_ms)
    }

    /// 开机自启是否需要（重新）注册
    pub fn task_outdated(&self) -> bool {
        self.autostart && self.installed_task.as_deref() != Some(&self.task_signature())
    }

    /// 实际生效的壁纸文件（自定义 → exe 同目录 sky_bg.* → None 表示用内置）
    pub fn wallpaper_path(&self) -> Option<PathBuf> {
        self.wallpaper
            .as_ref()
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(crate::find_external_bg)
    }
}
