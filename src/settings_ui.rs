//! 左下角“设置”按钮和设置对话框：开机自动对时、壁纸、检查更新

use crate::{COLOR_ERROR, COLOR_SUCCESS, COLOR_TEXT, COLOR_TEXT_DIM, TimeSyncApp};
use crate::{clock, settings::Settings, update, update::UpdateStatus};
use egui::{Color32, RichText, Stroke};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

const DIALOG_W: f32 = 440.0;
const ACCENT: Color32 = Color32::from_rgb(66, 133, 244);

impl TimeSyncApp {
    /// 当前壁纸文件的修改时间（用于热重载）
    pub(crate) fn wallpaper_mtime(&self) -> Option<std::time::SystemTime> {
        self.settings
            .wallpaper_path()
            .and_then(|p| std::fs::metadata(&p).ok()?.modified().ok())
    }

    // ─────────────────────────────────────────────────────────────────────
    // 后台任务：注册/删除计划任务、选图片、检查更新
    // ─────────────────────────────────────────────────────────────────────

    /// 按当前设置注册或删除计划任务（不是管理员时会弹 UAC）
    pub(crate) fn start_task_job(&mut self) {
        if self.task_busy {
            return;
        }
        self.task_busy = true;
        self.task_msg.clear();
        let want = self.settings.clone();
        let (tx, rx) = channel();
        self.task_rx = Some(rx);
        thread::spawn(move || {
            let code = if want.autostart {
                let threshold =
                    (want.threshold_ms != clock::MIN_ADJUST_MS).then_some(want.threshold_ms);
                clock::install(want.interval_min, threshold)
            } else {
                clock::uninstall()
            };
            let _ = tx.send((want.autostart, code));
        });
    }

    pub(crate) fn start_update_check(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        self.update_checked_at = Some(Instant::now());
        let (tx, rx) = channel();
        self.update_rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(update::check());
        });
    }

    fn start_pick_wallpaper(&mut self) {
        if self.file_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.file_rx = Some(rx);
        thread::spawn(move || {
            let result = match pick_image_file() {
                None => Ok(None),
                Some(path) => image::ImageReader::open(&path)
                    .and_then(|r| r.with_guessed_format())
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.into_dimensions().map_err(|e| e.to_string()))
                    .map(|_| Some(path))
                    .map_err(|e| format!("无法读取这张图片：{e}")),
            };
            let _ = tx.send(result);
        });
    }

    /// 每帧调用：收后台任务的结果
    pub(crate) fn poll_background_jobs(&mut self) {
        if let Some(rx) = &self.task_rx
            && let Ok((enable, code)) = rx.try_recv()
        {
            self.task_rx = None;
            self.task_busy = false;
            // 注册/删除成功时 clock 已把结果写进 settings.json，这里同步过来
            self.settings.installed_task = Settings::load().installed_task;
            if code == 0 {
                self.task_msg.clear();
            } else if enable {
                self.task_msg = "注册失败或取消了管理员确认，下次打开软件会再试；详情见日志".into();
            } else {
                self.task_msg = "删除计划任务失败或取消了管理员确认，详情见日志".into();
                self.settings.autostart = true;
                self.draft.autostart = true;
            }
            let _ = self.settings.save();
        }

        if let Some(rx) = &self.update_rx
            && let Ok(status) = rx.try_recv()
        {
            self.update_rx = None;
            self.update_status = Some(status);
        }
        // 软件一直开着时，每天再查一次
        if self.settings.check_update
            && self
                .update_checked_at
                .is_some_and(|t| t.elapsed() > Duration::from_secs(24 * 3600))
        {
            self.start_update_check();
        }

        if let Some(rx) = &self.file_rx
            && let Ok(result) = rx.try_recv()
        {
            self.file_rx = None;
            match result {
                Ok(Some(path)) => {
                    self.settings.wallpaper = Some(path);
                    self.wallpaper_msg.clear();
                    self.save_settings();
                    self.reload_wallpaper();
                }
                Ok(None) => {}
                Err(e) => self.wallpaper_msg = e,
            }
        }

        if self.show_settings
            && self
                .last_sync_read
                .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
        {
            self.last_sync_read = Some(Instant::now());
            self.last_sync = clock::last_sync_line();
        }
    }

    fn reload_wallpaper(&mut self) {
        self.bg_texture = None;
        self.bg_file_mtime = self.wallpaper_mtime();
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.settings.save() {
            self.task_msg = e;
        }
    }

    /// 对话框里改的对时参数和已生效的不同
    fn draft_changed(&self) -> bool {
        self.draft.autostart != self.settings.autostart
            || self.draft.interval_min != self.settings.interval_min
            || self.draft.threshold_ms != self.settings.threshold_ms
    }

    /// 应用对话框里的对时参数：保存，并按需注册/删除计划任务
    fn apply_task_draft(&mut self) {
        let had_task = self.settings.installed_task.is_some();
        self.settings.autostart = self.draft.autostart;
        self.settings.interval_min = self.draft.interval_min;
        self.settings.threshold_ms = self.draft.threshold_ms;
        self.save_settings();
        if self.settings.task_outdated() || (!self.settings.autostart && had_task) {
            self.start_task_job();
        }
    }

    fn open_settings(&mut self) {
        self.draft = self.settings.clone();
        self.show_settings = true;
        self.last_sync_read = None;
    }

    fn close_settings(&mut self) {
        if self.draft_changed() {
            self.apply_task_draft();
        }
        self.save_settings();
        self.show_settings = false;
    }

    // ─────────────────────────────────────────────────────────────────────
    // 左下角按钮
    // ─────────────────────────────────────────────────────────────────────

    pub(crate) fn draw_settings_button(&mut self, ui: &mut egui::Ui, screen: egui::Rect) {
        let size = egui::vec2(84.0, 32.0);
        let rect = egui::Rect::from_min_size(
            egui::pos2(screen.min.x + 16.0, screen.max.y - 16.0 - size.y),
            size,
        );
        let resp = ui.interact(rect, egui::Id::unique("settings_button"), egui::Sense::click());
        let painter = ui.painter();
        let alpha = if resp.hovered() { 120 } else { 85 };
        painter.rect_filled(rect, size.y / 2.0, Color32::from_rgba_unmultiplied(255, 255, 255, alpha));
        if resp.hovered() {
            painter.rect_stroke(
                rect,
                size.y / 2.0,
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
                egui::StrokeKind::Outside,
            );
        }
        let gear_center = egui::pos2(rect.min.x + 22.0, rect.center().y);
        draw_gear(painter, gear_center, Color32::WHITE);
        painter.text(
            egui::pos2(rect.min.x + 38.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "设置",
            egui::FontId::proportional(14.0),
            Color32::WHITE,
        );

        // 有新版本或自启注册失败时，右上角红点提醒
        let attention = matches!(self.update_status, Some(UpdateStatus::Available(..)))
            || (!self.task_busy && self.settings.task_outdated());
        if attention {
            painter.circle_filled(egui::pos2(rect.max.x - 6.0, rect.min.y + 6.0), 4.0, COLOR_ERROR);
        }

        let tip = match &self.update_status {
            Some(UpdateStatus::Available(v, _)) => format!("发现新版本 v{v}"),
            _ => "开机自动对时、壁纸、检查更新".to_string(),
        };
        if resp.on_hover_text(tip).clicked() {
            self.open_settings();
        }
    }

    // ─────────────────────────────────────────────────────────────────────
    // 设置对话框
    // ─────────────────────────────────────────────────────────────────────

    pub(crate) fn settings_dialog(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame {
            fill: Color32::from_rgba_unmultiplied(24, 30, 40, 245),
            corner_radius: 16.into(),
            stroke: Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 40)),
            inner_margin: egui::Margin::same(22),
            ..Default::default()
        };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("settings_dialog"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(140))
            .show(ctx, |ui| {
                ui.set_width(DIALOG_W);
                ui.spacing_mut().item_spacing.y = 8.0;

                ui.horizontal(|ui| {
                    ui.label(RichText::new("设置").size(20.0).color(Color32::WHITE).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("v{}", update::CURRENT_VERSION))
                                .size(12.0)
                                .color(COLOR_TEXT_DIM),
                        );
                    });
                });
                ui.add_space(4.0);

                // 窗口矮时中间部分可滚动，标题和“完成”按钮始终可见
                let max_h = (ctx.content_rect().height() - 190.0).max(160.0);
                egui::ScrollArea::vertical()
                    .max_height(max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;
                        self.section_autostart(ui);
                        separator(ui);
                        self.section_wallpaper(ui);
                        separator(ui);
                        self.section_update(ui);
                    });

                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(pill_button("完成", ACCENT, 96.0)).clicked() {
                        close = true;
                    }
                });
            });
        if close || modal.should_close() {
            self.close_settings();
        }
    }

    fn section_autostart(&mut self, ui: &mut egui::Ui) {
        section_title(ui, "自动对时");
        ui.checkbox(
            &mut self.draft.autostart,
            RichText::new("开机自动对时（推荐）").color(COLOR_TEXT),
        );
        ui.add_enabled_ui(self.draft.autostart, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("每").color(COLOR_TEXT));
                ui.add(
                    egui::DragValue::new(&mut self.draft.interval_min)
                        .range(1..=1440)
                        .speed(0.2)
                        .suffix(" 分钟"),
                );
                ui.label(RichText::new("对时一次，偏差超过").color(COLOR_TEXT));
                ui.add(
                    egui::DragValue::new(&mut self.draft.threshold_ms)
                        .range(0..=10_000)
                        .speed(0.5)
                        .suffix(" 毫秒"),
                );
                ui.label(RichText::new("就校正").color(COLOR_TEXT));
            });
        });
        ui.label(
            RichText::new("以系统计划任务运行，不打开界面也会对时；开机、睡眠唤醒后也各对时一次。")
                .size(12.0)
                .color(COLOR_TEXT_DIM),
        );

        // 状态 + 应用按钮
        ui.horizontal(|ui| {
            let (text, color) = self.task_status();
            ui.label(RichText::new(text).size(13.0).color(color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_apply = !self.task_busy
                    && (self.draft_changed()
                        || (self.draft.autostart && self.settings.task_outdated()));
                if ui
                    .add_enabled(can_apply, pill_button_if(can_apply, "应用", ACCENT, 72.0))
                    .clicked()
                {
                    self.apply_task_draft();
                }
            });
        });

        // 上次对时
        ui.horizontal(|ui| {
            let text = self
                .last_sync
                .as_deref()
                .map(describe_sync_line)
                .unwrap_or_else(|| "还没有自动对时记录".to_string());
            ui.label(RichText::new(text).size(12.0).color(COLOR_TEXT_DIM));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(link_button("打开日志")).clicked() {
                    let log = clock::log_path();
                    if log.exists() {
                        open_url(&log.display().to_string());
                    } else {
                        open_url(&clock::exe_dir().display().to_string());
                    }
                }
            });
        });
    }

    fn task_status(&self) -> (String, Color32) {
        if self.task_busy {
            return (
                "正在设置计划任务…（弹出管理员确认时请点“是”）".into(),
                COLOR_TEXT_DIM,
            );
        }
        if !self.task_msg.is_empty() {
            return (self.task_msg.clone(), COLOR_ERROR);
        }
        let s = &self.settings;
        if !s.autostart {
            ("● 未启用".into(), COLOR_TEXT_DIM)
        } else if s.task_outdated() {
            ("● 尚未生效（需要管理员确认）".into(), COLOR_ERROR)
        } else {
            (
                format!("● 已启用：每 {} 分钟，超过 {} 毫秒校正", s.interval_min, s.threshold_ms),
                COLOR_SUCCESS,
            )
        }
    }

    fn section_wallpaper(&mut self, ui: &mut egui::Ui) {
        section_title(ui, "壁纸");
        let current = match self.settings.wallpaper_path() {
            Some(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            None => "默认壁纸".to_string(),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("当前：").color(COLOR_TEXT_DIM));
            ui.label(RichText::new(current).color(COLOR_TEXT));
        });
        ui.horizontal(|ui| {
            let picking = self.file_rx.is_some();
            let label = if picking { "选择中…" } else { "选择图片…" };
            if ui
                .add_enabled(!picking, pill_button_if(!picking, label, ACCENT, 110.0))
                .clicked()
            {
                self.start_pick_wallpaper();
            }
            ui.add_space(6.0);
            let custom = self.settings.wallpaper.is_some();
            if ui
                .add_enabled(custom, pill_button_if(custom, "恢复默认", neutral(), 96.0))
                .clicked()
            {
                self.settings.wallpaper = None;
                self.wallpaper_msg.clear();
                self.save_settings();
                self.reload_wallpaper();
            }
        });
        if !self.wallpaper_msg.is_empty() {
            ui.label(RichText::new(&self.wallpaper_msg).size(12.0).color(COLOR_ERROR));
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("暗色遮罩").color(COLOR_TEXT));
            ui.add(egui::Slider::new(&mut self.settings.dim, 0..=230).show_value(false));
        });
        ui.label(
            RichText::new("支持 PNG、JPG。遮罩越浓，表盘和文字越清楚。")
                .size(12.0)
                .color(COLOR_TEXT_DIM),
        );
    }

    fn section_update(&mut self, ui: &mut egui::Ui) {
        section_title(ui, "更新");
        if ui
            .checkbox(
                &mut self.settings.check_update,
                RichText::new("启动时自动检查更新").color(COLOR_TEXT),
            )
            .changed()
        {
            self.save_settings();
        }
        ui.horizontal(|ui| {
            let checking = self.update_rx.is_some();
            if ui
                .add_enabled(!checking, pill_button_if(!checking, "检查更新", neutral(), 96.0))
                .clicked()
            {
                self.start_update_check();
            }
            ui.add_space(6.0);
            match (&self.update_status, checking) {
                (_, true) => {
                    ui.label(RichText::new("正在检查…").color(COLOR_TEXT_DIM));
                }
                (Some(UpdateStatus::Available(v, url)), _) => {
                    let url = url.clone();
                    ui.label(RichText::new(format!("发现新版本 v{v}")).color(COLOR_SUCCESS));
                    if ui.add(link_button("前往下载")).clicked() {
                        open_url(&url);
                    }
                }
                (Some(UpdateStatus::Latest), _) => {
                    ui.label(RichText::new("已是最新版本").color(COLOR_TEXT_DIM));
                }
                (Some(UpdateStatus::NoRelease), _) => {
                    ui.label(RichText::new("还没有发布版本").color(COLOR_TEXT_DIM));
                }
                (Some(UpdateStatus::Failed(e)), _) => {
                    ui.label(
                        RichText::new(format!("检查失败：{e}"))
                            .size(12.0)
                            .color(COLOR_ERROR),
                    );
                }
                (None, false) => {}
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("项目主页").color(COLOR_TEXT_DIM));
            if ui.add(link_button(&update::repo_url())).clicked() {
                open_url(&update::repo_url());
            }
        });
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 小部件和工具函数
// ─────────────────────────────────────────────────────────────────────────────

fn neutral() -> Color32 {
    Color32::from_rgba_unmultiplied(255, 255, 255, 40)
}

fn pill_button(text: &str, fill: Color32, width: f32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).size(14.0).color(Color32::WHITE))
        .min_size(egui::vec2(width, 32.0))
        .corner_radius(16.0)
        .fill(fill)
        .stroke(Stroke::NONE)
}

/// 禁用时换成明显的灰色，避免看起来还能点
fn pill_button_if(enabled: bool, text: &str, fill: Color32, width: f32) -> egui::Button<'static> {
    if enabled {
        return pill_button(text, fill, width);
    }
    egui::Button::new(
        RichText::new(text.to_string())
            .size(14.0)
            .color(Color32::from_rgba_unmultiplied(255, 255, 255, 90)),
    )
    .min_size(egui::vec2(width, 32.0))
    .corner_radius(16.0)
    .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 18))
    .stroke(Stroke::NONE)
}

fn link_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(text.to_string())
            .size(12.0)
            .color(Color32::from_rgb(120, 170, 255))
            .underline(),
    )
    .frame(false)
}

fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(text).size(15.0).color(Color32::WHITE).strong());
}

fn separator(ui: &mut egui::Ui) {
    ui.add_space(6.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().line_segment(
        [rect.left_center(), rect.right_center()],
        Stroke::new(0.5_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 60)),
    );
    ui.add_space(2.0);
}

/// 画一个齿轮图标
fn draw_gear(painter: &egui::Painter, c: egui::Pos2, color: Color32) {
    let teeth = 8;
    for i in 0..teeth {
        let a = i as f32 / teeth as f32 * std::f32::consts::TAU;
        let (s, co) = a.sin_cos();
        painter.line_segment(
            [
                egui::pos2(c.x + co * 5.0, c.y + s * 5.0),
                egui::pos2(c.x + co * 8.0, c.y + s * 8.0),
            ],
            Stroke::new(2.4_f32, color),
        );
    }
    painter.circle_stroke(c, 5.2, Stroke::new(2.2_f32, color));
    painter.circle_filled(c, 1.6, color);
}

/// 把日志行变成一句人话：“上次对时 15:16:03：偏差 -3 毫秒，在门槛内未调整”
fn describe_sync_line(line: &str) -> String {
    let time = line.get(11..19).unwrap_or("");
    let rest = line.get(24..).unwrap_or("");
    let offset = rest
        .split_whitespace()
        .find_map(|w| w.strip_prefix("offset="))
        .map(|v| v.trim_end_matches("ms").to_string());
    let action = if rest.starts_with("sync SET-FAIL") {
        "校正失败"
    } else if rest.starts_with("sync SET") {
        "已校正"
    } else if rest.starts_with("sync skip") {
        "在门槛内，未调整"
    } else {
        "获取网络时间失败"
    };
    match offset {
        Some(o) => format!("上次对时 {time}：偏差 {o} 毫秒，{action}"),
        None => format!("上次对时 {time}：{action}"),
    }
}

/// 用系统默认程序打开网址、文件或文件夹（不闪命令行窗口）
pub(crate) fn open_url(target: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    let target = HSTRING::from(target);
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// 系统“打开文件”对话框，只选 PNG/JPG
fn pick_image_file() -> Option<String> {
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    let mut buf = vec![0u16; 1024];
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: w!("图片 (*.png;*.jpg;*.jpeg)\0*.png;*.jpg;*.jpeg\0\0"),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: w!("选择壁纸"),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        lpstrDefExt: PCWSTR::null(),
        ..Default::default()
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn) }.as_bool();
    if !ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

#[cfg(test)]
mod tests {
    use super::describe_sync_line;

    #[test]
    fn describe() {
        let line = "2026-12-17 15:16:03.193 sync skip(<=5ms) offset=-3ms err=±31ms used=4/4 sources=[]";
        assert_eq!(describe_sync_line(line), "上次对时 15:16:03：偏差 -3 毫秒，在门槛内，未调整");
        let line = "2026-12-17 15:11:03.333 sync SET offset=+61ms err=±30ms sources=[]";
        assert_eq!(describe_sync_line(line), "上次对时 15:11:03：偏差 +61 毫秒，已校正");
    }
}
