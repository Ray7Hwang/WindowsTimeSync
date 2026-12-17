#![windows_subsystem = "windows"]

mod clock;
mod settings;
mod settings_ui;
mod update;

use settings::Settings;
use settings_ui::open_url;
use update::UpdateStatus;

use chrono::{DateTime, Datelike, Local, Timelike};
use chrono_tz::Tz;
use eframe::egui;
use egui::{Color32, FontFamily, FontId, Stroke, ViewportBuilder};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

// ═══════════════════════════════════════════════════════════════════════════════
// 时区常量（避免每帧重复解析）
// ═══════════════════════════════════════════════════════════════════════════════

const TZ_NEW_YORK: Tz = Tz::America__New_York;
const TZ_LONDON: Tz = Tz::Europe__London;

// ═══════════════════════════════════════════════════════════════════════════════
// 配色方案
// ═══════════════════════════════════════════════════════════════════════════════

const COLOR_TEXT: Color32 = Color32::from_rgb(230, 237, 243); // 主文字
const COLOR_TEXT_DIM: Color32 = Color32::from_rgb(125, 133, 144); // 次要文字

const COLOR_SUCCESS: Color32 = Color32::from_rgb(63, 185, 80); // 成功绿
const COLOR_ERROR: Color32 = Color32::from_rgb(248, 81, 73); // 错误红
const COLOR_CYAN: Color32 = Color32::from_rgb(121, 192, 255); // 高亮青

// ═══════════════════════════════════════════════════════════════════════════════
// UI 布局常量
// ═══════════════════════════════════════════════════════════════════════════════

const CLOCK_RADIUS: f32 = 170.0; // 表盘半径 (154 * 1.1)

// ═══════════════════════════════════════════════════════════════════════════════
// 数据结构
// ═══════════════════════════════════════════════════════════════════════════════

struct SyncResult {
    ntp_time: Option<DateTime<Local>>,
    diff: Option<i64>,
    status: String,
    success: bool,
    is_check: bool, // true=仅查询(不触发同步按钮光晕), false=用户主动同步
}

struct TimeSyncApp {
    local_time: DateTime<Local>,
    ntp_time: Option<DateTime<Local>>,
    time_diff: Option<i64>,
    sync_status: String,
    status_color: Color32,
    is_admin: bool,
    is_syncing: bool,
    is_checking: bool,
    sync_receiver: Option<Receiver<SyncResult>>,
    bg_texture: Option<egui::TextureHandle>,
    bg_file_mtime: Option<std::time::SystemTime>, // 外部背景图修改时间，用于热重载
    bg_file_check: std::time::Instant,            // 轮询节流计时
    sync_spin_angle: f32,
    sync_done_at: Option<std::time::Instant>,
    sync_done_success: bool,
    last_check_time: std::time::Instant,
    // 时钟背景缓存 ([center_x_i32, center_y_i32], hour, shapes)
    clock_bg_cache: Option<([i32; 2], u32, Vec<egui::Shape>)>,
    // 闹钟计时器
    timer_end: Option<std::time::Instant>,
    timer_total_secs: u64,
    alarm_playing: bool,
    alarm_start: Option<std::time::Instant>, // 闹钟开始播放时刻，用于自动清除
    alarm_cancel: Arc<AtomicBool>,
    // 自定义闹钟
    custom_timer_mins: u64,
    custom_editing: bool,
    custom_input: String,
    // ── 设置 ──
    settings: Settings,
    /// 设置对话框里正在编辑的对时参数（点“应用”后才生效）
    draft: Settings,
    show_settings: bool,
    task_busy: bool,
    task_msg: String,
    task_rx: Option<Receiver<(bool, i32)>>,
    file_rx: Option<Receiver<Result<Option<String>, String>>>,
    wallpaper_msg: String,
    update_status: Option<UpdateStatus>,
    update_rx: Option<Receiver<UpdateStatus>>,
    update_checked_at: Option<std::time::Instant>,
    last_sync: Option<String>,
    last_sync_read: Option<std::time::Instant>,
}

impl Default for TimeSyncApp {
    fn default() -> Self {
        let mut app = Self {
            local_time: Local::now(),
            ntp_time: None,
            time_diff: None,
            sync_status: String::new(),
            status_color: COLOR_TEXT_DIM,
            is_admin: is_admin(),
            is_syncing: false,
            is_checking: false,
            sync_receiver: None,
            bg_texture: None,
            bg_file_mtime: None,
            bg_file_check: std::time::Instant::now(),
            sync_spin_angle: 0.0,
            sync_done_at: None,
            sync_done_success: false,
            last_check_time: std::time::Instant::now(),
            clock_bg_cache: None,
            timer_end: None,
            timer_total_secs: 0,
            alarm_playing: false,
            alarm_start: None,
            alarm_cancel: Arc::new(AtomicBool::new(false)),
            custom_timer_mins: 0,
            custom_editing: false,
            custom_input: String::new(),
            settings: Settings::load(),
            draft: Settings::default(),
            show_settings: false,
            task_busy: false,
            task_msg: String::new(),
            task_rx: None,
            file_rx: None,
            wallpaper_msg: String::new(),
            update_status: None,
            update_rx: None,
            update_checked_at: None,
            last_sync: None,
            last_sync_read: None,
        };
        app.bg_file_mtime = app.wallpaper_mtime();
        // 启动时自动查询 NTP 时间（仅查询，不设置系统时间）
        app.start_check_thread();
        // 开机自启默认开启：打开过一次软件就注册计划任务（设置变了或 exe 换了位置会重新注册）
        if app.settings.task_outdated() {
            app.start_task_job();
        }
        if app.settings.check_update {
            app.start_update_check();
        }
        app
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// UI 渲染
// ═══════════════════════════════════════════════════════════════════════════════

impl eframe::App for TimeSyncApp {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx_owned = root_ui.ctx().clone();
        let ctx = &ctx_owned;
        self.local_time = Local::now();

        // 同步中时旋转刷新图标
        if self.is_syncing {
            self.sync_spin_angle += 0.08;
        }

        // 每30秒自动查询一次 NTP 时间（避免频繁调用）
        if !self.is_syncing
            && !self.is_checking
            && self.last_check_time.elapsed() > Duration::from_secs(30)
        {
            self.last_check_time = std::time::Instant::now();
            self.start_check_thread();
        }

        if let Some(rx) = &self.sync_receiver
            && let Ok(result) = rx.try_recv()
        {
            self.is_syncing = false;
            self.is_checking = false;
            self.ntp_time = result.ntp_time;
            self.time_diff = result.diff;
            self.sync_status = result.status;
            // 光晕动画只在用户主动同步时触发，自动查询不触发
            if !result.is_check {
                self.sync_done_success = result.success;
                self.sync_done_at = Some(std::time::Instant::now());
            }
            self.status_color = if result.success {
                COLOR_SUCCESS
            } else {
                COLOR_ERROR
            };
            self.sync_receiver = None;
        }

        // 5秒后重置图标颜色
        if let Some(done_at) = self.sync_done_at
            && done_at.elapsed() > Duration::from_secs(5)
        {
            self.sync_done_at = None;
        }

        // ── 闹钟到期检测 ──
        if let Some(end) = self.timer_end
            && std::time::Instant::now() >= end
            && !self.alarm_playing
        {
            self.alarm_playing = true;
            self.alarm_start = Some(std::time::Instant::now());
            // 取消上一次可能仍在播放的闹钟
            self.alarm_cancel.store(true, Ordering::Relaxed);
            let cancel = Arc::new(AtomicBool::new(false));
            self.alarm_cancel = cancel.clone();
            // 强制弹出窗口到最前面
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            // 在后台线程播放闹钟声音
            thread::spawn(move || {
                play_alarm_sound(&cancel);
            });
        }

        // ── 闹钟自动清除（播放约7秒后自动复位，无需用户手动点击）──
        if self.alarm_playing
            && self.alarm_start
                .map(|t| t.elapsed() > Duration::from_secs(7))
                .unwrap_or(false)
        {
            self.alarm_playing = false;
            self.alarm_start = None;
            self.timer_end = None;
            self.timer_total_secs = 0;
        }

        // ── 外部背景图热重载（每2秒轮询文件修改时间）──
        if self.bg_file_check.elapsed() > Duration::from_secs(2) {
            self.bg_file_check = std::time::Instant::now();
            let new_mtime = self.wallpaper_mtime();
            if new_mtime != self.bg_file_mtime {
                self.bg_file_mtime = new_mtime;
                self.bg_texture = None; // 失效，下帧重新加载
            }
        }

        let panel_frame = egui::Frame {
            fill: Color32::TRANSPARENT,
            inner_margin: egui::Margin::symmetric(8, 8),
            ..Default::default()
        };

        egui::CentralPanel::default()
            .frame(panel_frame)
            .show(root_ui, |ui| {
                // ── 蓝天白云背景 ──
                let rect = ctx.input(|i| i.content_rect());
                let texture = self.bg_texture.get_or_insert_with(|| {
                    // 优先加载外部图片（内容嗅探识别真实格式，不依赖扩展名）
                    let img = self
                        .settings
                        .wallpaper_path()
                        .and_then(|p| {
                            image::ImageReader::open(&p)
                                .ok()
                                .and_then(|r| r.with_guessed_format().ok())
                                .and_then(|r| r.decode().ok())
                        })
                        .unwrap_or_else(|| {
                            let bytes = include_bytes!("../assets/sky_bg.png");
                            image::load_from_memory(bytes).expect("decode sky_bg.png")
                        });
                    let rgba = img.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                    ctx.load_texture("sky_bg", color_image, egui::TextureOptions::LINEAR)
                });
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                let mut mesh = egui::Mesh::with_texture(texture.id());
                mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
                ui.painter().add(egui::Shape::mesh(mesh));

                // ── 半透明灰色遮罩（增强对比度） ──
                ui.painter().rect_filled(
                    rect,
                    0.0,
                    Color32::from_rgba_unmultiplied(0, 0, 0, self.settings.dim),
                );

                // ═══════════════════════════════════════════════════════════════
                // 横向布局: 左=时钟, 右=信息面板
                // ═══════════════════════════════════════════════════════════════
                // 内容尺寸常量（用于居中计算）
                let clock_side = CLOCK_RADIUS * 2.0 + 40.0; // 380.0
                let panel_w = 360.0f32;
                let pill_h = 34.0f32;
                let content_w = clock_side + 8.0 + panel_w; // 748.0
                // 右侧面板高度估算（frame边距36 + 内容~419）
                let content_h = (pill_h + 8.0 + clock_side).max(455.0);
                let available_size = ui.available_size();
                let v_pad = ((available_size.y - content_h) / 2.0).max(0.0);
                let h_pad = ((available_size.x - content_w) / 2.0).max(0.0);

                ui.add_space(v_pad);
                ui.horizontal(|ui| {
                    ui.add_space(h_pad);
                    // ─── 左侧: 计时按钮 + 时钟表盘 ───
                    ui.vertical(|ui| {
                        ui.set_min_width(clock_side);
                        ui.set_max_width(clock_side);

                        // ── 计时按钮行（表盘正上方，与右侧框顶部天然对齐）──
                        let pill_gap = 8.0;
                        let timers = [(15, "15m"), (45, "45m"), (90, "90m")];

                        // 分配整行空间，获取精确的绝对坐标
                        let (_, row_rect) = ui.allocate_space(egui::vec2(clock_side, pill_h));
                        let timer_y = row_rect.min.y;
                        let timer_right = row_rect.max.x;

                        let mut x_offset = timer_right;

                        // ── 管理员状态小图标（按钮行最左侧）──
                        {
                            let (dot_color, status_text) = if self.is_admin {
                                (COLOR_SUCCESS, "● 管理员")
                            } else {
                                (COLOR_ERROR, "● 需要管理员权限")
                            };
                            // 计算文字起点：行最左侧，垂直居中
                            let left_x = row_rect.min.x;
                            let text_pos = egui::pos2(left_x, row_rect.center().y);
                            ui.painter().text(
                                text_pos,
                                egui::Align2::LEFT_CENTER,
                                status_text,
                                egui::FontId::proportional(12.0),
                                dot_color,
                            );
                        }

                        for &(mins, lbl) in timers.iter().rev() {
                            let pill_w = 62.0;
                            let pill_rect = egui::Rect::from_min_size(
                                egui::pos2(x_offset - pill_w, timer_y),
                                egui::vec2(pill_w, pill_h),
                            );
                            x_offset -= pill_w + pill_gap;

                            let secs = mins as u64 * 60;
                            let is_active =
                                self.timer_end.is_some() && self.timer_total_secs == secs;

                            // 背景：灰色底 + 红色从左向右按剩余时间比例收缩
                            ui.painter().rect_filled(
                                pill_rect,
                                pill_h / 2.0,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 85),
                            );
                            if is_active {
                                let fraction = if self.alarm_playing {
                                    1.0f32
                                } else if let Some(end) = self.timer_end {
                                    let rem =
                                        end.saturating_duration_since(std::time::Instant::now());
                                    (rem.as_secs_f32() / self.timer_total_secs as f32)
                                        .clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };
                                if fraction > 0.0 {
                                    let clip = egui::Rect::from_min_max(
                                        pill_rect.min,
                                        egui::pos2(
                                            pill_rect.min.x + pill_w * fraction,
                                            pill_rect.max.y,
                                        ),
                                    );
                                    ui.painter().with_clip_rect(clip).rect_filled(
                                        pill_rect,
                                        pill_h / 2.0,
                                        Color32::from_rgba_unmultiplied(234, 67, 83, 220),
                                    );
                                }
                            }

                            // 文字
                            let display_text = if is_active {
                                if self.alarm_playing {
                                    "⏰".to_string()
                                } else if let Some(end) = self.timer_end {
                                    let remaining =
                                        end.saturating_duration_since(std::time::Instant::now());
                                    let rm = remaining.as_secs() / 60;
                                    let rs = remaining.as_secs() % 60;
                                    format!("{}:{:02}", rm, rs)
                                } else {
                                    lbl.to_string()
                                }
                            } else {
                                lbl.to_string()
                            };

                            ui.painter().text(
                                pill_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                &display_text,
                                egui::FontId::proportional(14.0),
                                Color32::WHITE,
                            );

                            // 点击检测
                            let resp = ui.allocate_rect(pill_rect, egui::Sense::click());
                            if resp.clicked() {
                                if self.alarm_playing {
                                    self.alarm_playing = false;
                                    self.alarm_cancel.store(true, Ordering::Relaxed);
                                    self.timer_end = None;
                                    self.timer_total_secs = 0;
                                } else if is_active {
                                    self.timer_end = None;
                                    self.timer_total_secs = 0;
                                } else {
                                    self.alarm_playing = false;
                                    self.alarm_cancel.store(true, Ordering::Relaxed);
                                    self.timer_total_secs = secs;
                                    self.timer_end =
                                        Some(std::time::Instant::now() + Duration::from_secs(secs));
                                }
                            }

                            if resp.hovered() {
                                ui.painter().rect(
                                    pill_rect,
                                    pill_h / 2.0,
                                    Color32::TRANSPARENT,
                                    Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 160),
                                    ),
                                    egui::StrokeKind::Outside,
                                );
                            }
                        }

                        // ── 自定义闹钟按钮 ──
                        {
                            let pill_w = 62.0;
                            let pill_rect = egui::Rect::from_min_size(
                                egui::pos2(x_offset - pill_w, timer_y),
                                egui::vec2(pill_w, pill_h),
                            );

                            let custom_secs = self.custom_timer_mins * 60;
                            let is_custom_active = self.timer_end.is_some()
                                && self.custom_timer_mins > 0
                                && self.timer_total_secs == custom_secs;

                            if self.custom_editing {
                                ui.painter().rect_filled(
                                    pill_rect,
                                    pill_h / 2.0,
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 130),
                                );

                                let input_rect = pill_rect.shrink2(egui::vec2(10.0, 5.0));
                                let mut input = self.custom_input.clone();
                                let te = egui::TextEdit::singleline(&mut input)
                                    .font(egui::FontId::proportional(14.0))
                                    .text_color(Color32::WHITE)
                                    .align(egui::Align2::CENTER_CENTER)
                                    .desired_width(input_rect.width())
                                    .frame(egui::Frame::NONE)
                                    .return_key(None);
                                let resp = ui.put(input_rect, te);
                                self.custom_input = input;

                                resp.request_focus();

                                let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                                if enter_pressed {
                                    self.custom_editing = false;
                                    if let Ok(mins) = self.custom_input.trim().parse::<u64>()
                                        && mins > 0
                                    {
                                        self.custom_timer_mins = mins;
                                        self.alarm_playing = false;
                                        self.alarm_cancel.store(true, Ordering::Relaxed);
                                        self.timer_total_secs = mins * 60;
                                        self.timer_end = Some(
                                            std::time::Instant::now()
                                                + Duration::from_secs(mins * 60),
                                        );
                                    }
                                    self.custom_input.clear();
                                }
                                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                    self.custom_editing = false;
                                    self.custom_input.clear();
                                }
                            } else {
                                // 背景：灰色底 + 红色按剩余时间收缩
                                ui.painter().rect_filled(
                                    pill_rect,
                                    pill_h / 2.0,
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 85),
                                );
                                if is_custom_active {
                                    let fraction = if self.alarm_playing {
                                        1.0f32
                                    } else if let Some(end) = self.timer_end {
                                        let rem = end
                                            .saturating_duration_since(std::time::Instant::now());
                                        (rem.as_secs_f32() / self.timer_total_secs as f32)
                                            .clamp(0.0, 1.0)
                                    } else {
                                        0.0
                                    };
                                    if fraction > 0.0 {
                                        let clip = egui::Rect::from_min_max(
                                            pill_rect.min,
                                            egui::pos2(
                                                pill_rect.min.x + pill_w * fraction,
                                                pill_rect.max.y,
                                            ),
                                        );
                                        ui.painter().with_clip_rect(clip).rect_filled(
                                            pill_rect,
                                            pill_h / 2.0,
                                            Color32::from_rgba_unmultiplied(234, 67, 83, 220),
                                        );
                                    }
                                }

                                let display_text = if is_custom_active {
                                    if self.alarm_playing {
                                        "⏰".to_string()
                                    } else if let Some(end) = self.timer_end {
                                        let remaining = end
                                            .saturating_duration_since(std::time::Instant::now());
                                        let rm = remaining.as_secs() / 60;
                                        let rs = remaining.as_secs() % 60;
                                        format!("{}:{:02}", rm, rs)
                                    } else {
                                        "+".to_string()
                                    }
                                } else if self.custom_timer_mins > 0 {
                                    format!("{}m", self.custom_timer_mins)
                                } else {
                                    "+".to_string()
                                };

                                ui.painter().text(
                                    pill_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    &display_text,
                                    egui::FontId::proportional(14.0),
                                    Color32::WHITE,
                                );

                                let resp = ui.allocate_rect(pill_rect, egui::Sense::click());
                                if resp.double_clicked() {
                                    self.custom_editing = true;
                                    self.custom_input = if self.custom_timer_mins > 0 {
                                        self.custom_timer_mins.to_string()
                                    } else {
                                        String::new()
                                    };
                                } else if resp.clicked() {
                                    if self.alarm_playing {
                                        self.alarm_playing = false;
                                        self.alarm_cancel.store(true, Ordering::Relaxed);
                                        self.timer_end = None;
                                        self.timer_total_secs = 0;
                                    } else if is_custom_active {
                                        self.timer_end = None;
                                        self.timer_total_secs = 0;
                                    } else if self.custom_timer_mins > 0 {
                                        self.alarm_playing = false;
                                        self.alarm_cancel.store(true, Ordering::Relaxed);
                                        self.timer_total_secs = custom_secs;
                                        self.timer_end = Some(
                                            std::time::Instant::now()
                                                + Duration::from_secs(custom_secs),
                                        );
                                    }
                                }

                                if resp.hovered() {
                                    ui.painter().rect(
                                        pill_rect,
                                        pill_h / 2.0,
                                        Color32::TRANSPARENT,
                                        Stroke::new(
                                            1.0_f32,
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 160),
                                        ),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                            }
                        }

                        // 按钮与时钟间的间距
                        ui.add_space(8.0);
                        draw_world_clock(
                            ui,
                            &self.local_time,
                            clock_side,
                            &mut self.clock_bg_cache,
                        );
                    });

                    ui.add_space(8.0);

                    // ─── 右侧: 信息面板（顶部对齐）───
                    ui.vertical(|ui| {
                        {
                            ui.set_max_width(panel_w);

                            // 顶部与计时按钮行顶部对齐（面板内边距8 = 8px 与 timer_y 一致）

                            // ── 磨砂玻璃卡片 ──
                            egui::Frame::new()
                                .fill(Color32::from_rgba_unmultiplied(10, 10, 20, 100))
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 130),
                                ))
                                .corner_radius(16.0)
                                .inner_margin(egui::Margin::symmetric(20, 18))
                                .show(ui, |ui| {
                                    // ── 时区标签 ──
                                    ui.vertical_centered(|ui| {
                                        let tz_offset =
                                            self.local_time.offset().local_minus_utc() / 3600;
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "北京 (UTC{:+})",
                                                tz_offset
                                            ))
                                            .color(Color32::from_rgba_unmultiplied(
                                                255, 255, 255, 240,
                                            ))
                                            .size(15.0),
                                        );
                                    });
                                    ui.add_space(6.0);

                                    // ── 主时间（大号、醒目） ──
                                    ui.vertical_centered(|ui| {
                                        let time_str =
                                            self.local_time.format("%H:%M:%S").to_string();
                                        let millis = format!(
                                            ".{:03}",
                                            self.local_time.timestamp_subsec_millis()
                                        );
                                        ui.horizontal(|ui| {
                                            // 只以 HH:MM:SS 宽度居中，毫秒悬挂在右侧
                                            let time_only_width = 260.0;
                                            ui.add_space(
                                                (ui.available_width() - time_only_width) / 2.0,
                                            );
                                            ui.label(
                                                egui::RichText::new(&time_str)
                                                    .color(Color32::WHITE)
                                                    .size(54.0)
                                                    .family(FontFamily::Monospace),
                                            );
                                            ui.label(
                                                egui::RichText::new(&millis)
                                                    .color(Color32::from_rgba_unmultiplied(
                                                        255, 255, 255, 230,
                                                    ))
                                                    .size(22.0)
                                                    .family(FontFamily::Monospace),
                                            );
                                        });
                                    });
                                    ui.add_space(4.0);

                                    // ── 日期 ──
                                    ui.vertical_centered(|ui| {
                                        let date_str =
                                            self.local_time.format("%Y-%m-%d").to_string();
                                        let weekday = get_weekday_str(self.local_time.weekday());
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{}  {}",
                                                date_str, weekday
                                            ))
                                            .color(Color32::from_rgba_unmultiplied(
                                                255, 255, 255, 230,
                                            ))
                                            .size(15.0),
                                        );
                                    });

                                    ui.add_space(20.0);

                                    // ── 分割线 ──
                                    let sep_rect = ui
                                        .allocate_exact_size(
                                            egui::vec2(panel_w, 1.0),
                                            egui::Sense::hover(),
                                        )
                                        .0;
                                    ui.painter().line_segment(
                                        [sep_rect.left_center(), sep_rect.right_center()],
                                        Stroke::new(
                                            0.5_f32,
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 130),
                                        ),
                                    );

                                    ui.add_space(16.0);

                                    // ── 信息网格：NTP|误差 + 纽约|伦敦 ──
                                    {
                                        let col_w = panel_w / 2.0;
                                        let label_color =
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 220);
                                        let dim_color =
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 180);

                                        // NTP 数据
                                        let color_ntp_yellow = Color32::from_rgb(242, 178, 51);
                                        // 网络时间 = 本地时间 + 最近一次测得的偏差（实时走动，不是查询那一刻的快照）
                                        let live_ntp = match (self.ntp_time, self.time_diff) {
                                            (Some(_), Some(d)) => {
                                                Some(self.local_time + chrono::Duration::milliseconds(d))
                                            }
                                            (t, _) => t,
                                        };
                                        let ntp_text = if let Some(ntp) = live_ntp {
                                            // U6: NTP 时间显示到毫秒，与本地时间对齐
                                            format!(
                                                "{}.{:03}",
                                                ntp.format("%H:%M:%S"),
                                                ntp.timestamp_subsec_millis()
                                            )
                                        } else {
                                            "-- : -- : --".to_string()
                                        };
                                        let ntp_color = if self.ntp_time.is_some() {
                                            color_ntp_yellow
                                        } else {
                                            dim_color
                                        };
                                        // U2: 误差颜色动态化：绿<50ms，黄<500ms，红≥500ms
                                        let (diff_text, diff_color) =
                                            if let Some(diff_ms) = self.time_diff {
                                                let abs_diff = diff_ms.unsigned_abs();
                                                let c = if abs_diff < 50 {
                                                    COLOR_SUCCESS
                                                } else if abs_diff < 500 {
                                                    Color32::from_rgb(242, 178, 51)
                                                } else {
                                                    COLOR_ERROR
                                                };
                                                (format!("{}ms", diff_ms), c)
                                            } else {
                                                ("--".to_string(), dim_color)
                                            };

                                        // 时区数据（使用顶层常量，避免每帧解析）
                                        let ny_time = self
                                            .local_time
                                            .with_timezone(&TZ_NEW_YORK)
                                            .format("%H:%M:%S")
                                            .to_string();
                                        let ld_time = self
                                            .local_time
                                            .with_timezone(&TZ_LONDON)
                                            .format("%H:%M:%S")
                                            .to_string();

                                        // ── 第一组：NTP | 误差 ──
                                        egui::Grid::new("ntp_grid")
                                            .num_columns(2)
                                            .min_col_width(col_w)
                                            .max_col_width(col_w)
                                            .spacing(egui::vec2(0.0, 3.0))
                                            .show(ui, |ui| {
                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new("NTP")
                                                            .color(label_color)
                                                            .size(14.0),
                                                    );
                                                });
                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new("误差")
                                                            .color(label_color)
                                                            .size(14.0),
                                                    );
                                                });
                                                ui.end_row();

                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new(&ntp_text)
                                                            .color(ntp_color)
                                                            .size(17.0)
                                                            .family(FontFamily::Monospace),
                                                    );
                                                });
                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new(&diff_text)
                                                            .color(diff_color)
                                                            .size(17.0)
                                                            .family(FontFamily::Monospace),
                                                    );
                                                });
                                                ui.end_row();
                                            });

                                        ui.add_space(12.0);

                                        // ── 第二组：纽约 | 伦敦 ──
                                        egui::Grid::new("tz_grid")
                                            .num_columns(2)
                                            .min_col_width(col_w)
                                            .max_col_width(col_w)
                                            .spacing(egui::vec2(0.0, 3.0))
                                            .show(ui, |ui| {
                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new("美股 (纽约)")
                                                            .color(label_color)
                                                            .size(14.0),
                                                    );
                                                });
                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new("欧洲 (伦敦)")
                                                            .color(label_color)
                                                            .size(14.0),
                                                    );
                                                });
                                                ui.end_row();

                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new(&ny_time)
                                                            .color(COLOR_CYAN)
                                                            .size(17.0)
                                                            .family(FontFamily::Monospace),
                                                    );
                                                });
                                                ui.vertical_centered(|ui| {
                                                    ui.label(
                                                        egui::RichText::new(&ld_time)
                                                            .color(COLOR_CYAN)
                                                            .size(17.0)
                                                            .family(FontFamily::Monospace),
                                                    );
                                                });
                                                ui.end_row();
                                            });
                                    }

                                    ui.add_space(20.0);

                                    // ── 分割线 ──
                                    let sep_rect2 = ui
                                        .allocate_exact_size(
                                            egui::vec2(panel_w, 1.0),
                                            egui::Sense::hover(),
                                        )
                                        .0;
                                    ui.painter().line_segment(
                                        [sep_rect2.left_center(), sep_rect2.right_center()],
                                        Stroke::new(
                                            0.5_f32,
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 130),
                                        ),
                                    );

                                    ui.add_space(16.0);

                                    // ── 按钮（磨砂玻璃质感） ──
                                    ui.horizontal(|ui| {
                                        let btn_w = (panel_w - 12.0) / 2.0;
                                        let btn_h = 42.0;
                                        let btn_radius = 20.0; // 大圆角 = Apple 药丸风格

                                        let btn_text = if self.is_syncing {
                                            "同步中..."
                                        } else {
                                            "立即同步"
                                        };
                                        let btn_enabled = self.is_admin && !self.is_syncing;
                                        let btn_fill = if btn_enabled {
                                            Color32::from_rgba_unmultiplied(66, 133, 244, 230) // 蓝色 (照片图标)
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 120)
                                        };
                                        let btn_text_color = if btn_enabled {
                                            Color32::WHITE
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 200)
                                        };

                                        let sync_btn = egui::Button::new(
                                            egui::RichText::new(btn_text)
                                                .size(15.0)
                                                .color(btn_text_color),
                                        )
                                        .min_size(egui::vec2(btn_w, btn_h))
                                        .corner_radius(btn_radius)
                                        .fill(btn_fill)
                                        .stroke(Stroke::NONE);
                                        let sync_resp = ui.add_enabled(btn_enabled, sync_btn);
                                        if sync_resp.clicked() {
                                            self.sync_spin_angle = 0.0;
                                            self.start_sync_thread();
                                        }

                                        // ── 在按钮上绘制旋转刷新图标 ──
                                        {
                                            let btn_rect = sync_resp.rect;
                                            let icon_r = 7.0; // 图标半径
                                            let icon_center = egui::pos2(
                                                btn_rect.center().x - 42.0, // 文字左侧
                                                btn_rect.center().y,
                                            );
                                            let base_angle = self.sync_spin_angle;
                                            let icon_color =
                                                if let Some(done_at) = self.sync_done_at {
                                                    if done_at.elapsed() < Duration::from_secs(5) {
                                                        if self.sync_done_success {
                                                            Color32::from_rgb(100, 180, 255) // 成功：蓝色
                                                        } else {
                                                            COLOR_ERROR // 失败：红色
                                                        }
                                                    } else {
                                                        btn_text_color
                                                    }
                                                } else {
                                                    btn_text_color
                                                };

                                            // 绘制 270° 弧线
                                            let arc_segments = 20;
                                            let arc_span = std::f32::consts::TAU * 0.75; // 270°
                                            let points: Vec<egui::Pos2> = (0..=arc_segments)
                                                .map(|i| {
                                                    let t = i as f32 / arc_segments as f32;
                                                    let a = base_angle + t * arc_span;
                                                    egui::pos2(
                                                        icon_center.x + icon_r * a.cos(),
                                                        icon_center.y + icon_r * a.sin(),
                                                    )
                                                })
                                                .collect();
                                            for pair in points.windows(2) {
                                                ui.painter().line_segment(
                                                    [pair[0], pair[1]],
                                                    Stroke::new(1.5_f32, icon_color),
                                                );
                                            }

                                            // 箭头（弧线末端）
                                            let arrow_angle = base_angle + arc_span;
                                            let arrow_tip = egui::pos2(
                                                icon_center.x + icon_r * arrow_angle.cos(),
                                                icon_center.y + icon_r * arrow_angle.sin(),
                                            );
                                            let arrow_len = 4.0;
                                            let a1 = arrow_angle + 2.2;
                                            let a2 = arrow_angle + 0.8;
                                            let p1 = egui::pos2(
                                                arrow_tip.x + arrow_len * a1.cos(),
                                                arrow_tip.y + arrow_len * a1.sin(),
                                            );
                                            let p2 = egui::pos2(
                                                arrow_tip.x + arrow_len * a2.cos(),
                                                arrow_tip.y + arrow_len * a2.sin(),
                                            );
                                            ui.painter().add(egui::Shape::convex_polygon(
                                                vec![arrow_tip, p1, p2],
                                                icon_color,
                                                Stroke::NONE,
                                            ));
                                        }

                                        // U4: 同步完成光晕脉冲（0.6秒扩散淡出）
                                        if let Some(done_at) = self.sync_done_at {
                                            let t = (done_at.elapsed().as_secs_f32() / 0.6)
                                                .clamp(0.0, 1.0);
                                            if t < 1.0 {
                                                let glow_r = btn_h / 2.0 + t * btn_h * 0.6;
                                                let alpha = ((1.0 - t) * 90.0) as u8;
                                                let glow_color = if self.sync_done_success {
                                                    Color32::from_rgba_unmultiplied(
                                                        66, 133, 244, alpha,
                                                    )
                                                } else {
                                                    Color32::from_rgba_unmultiplied(
                                                        248, 81, 73, alpha,
                                                    )
                                                };
                                                ui.painter().circle_stroke(
                                                    sync_resp.rect.center(),
                                                    glow_r,
                                                    Stroke::new(2.0_f32, glow_color),
                                                );
                                            }
                                        }

                                        ui.add_space(12.0);

                                        let verify_btn = egui::Button::new(
                                            egui::RichText::new("↗  time.is 验证")
                                                .size(15.0)
                                                .color(Color32::WHITE),
                                        )
                                        .min_size(egui::vec2(btn_w, btn_h))
                                        .corner_radius(btn_radius)
                                        .fill(Color32::from_rgba_unmultiplied(27, 183, 141, 200))
                                        .stroke(Stroke::new(
                                            0.5_f32,
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 100),
                                        ));
                                        if ui.add(verify_btn).clicked() {
                                            open_url("https://time.is/");
                                        }
                                    }); // close buttons horizontal
                                }); // close 磨砂玻璃卡片 Frame
                        } // close 右侧内容块
                    }); // close 右侧 vertical
                });

                self.draw_settings_button(ui, rect);
            });

        self.poll_background_jobs();
        if self.show_settings {
            self.settings_dialog(ctx);
        }

        ctx.request_repaint_after(Duration::from_millis(30));
    }
}

impl TimeSyncApp {
    /// 仅查询 NTP 时间（不设置系统时间）
    fn start_check_thread(&mut self) {
        self.is_checking = true;
        self.sync_status = "查询中...".to_string();
        self.status_color = COLOR_TEXT_DIM;

        let (tx, rx) = channel();
        self.sync_receiver = Some(rx);

        thread::spawn(move || match clock::measure(1) {
            Ok(m) => {
                let diff_ms = m.offset_ms;
                let _ = tx.send(SyncResult {
                    ntp_time: Some(network_now(diff_ms)),
                    diff: Some(diff_ms),
                    status: format!("误差 {:+}ms（±{}ms）", diff_ms, m.err_ms),
                    success: true,
                    is_check: true,
                });
            }
            Err(e) => {
                let _ = tx.send(SyncResult {
                    ntp_time: None,
                    diff: None,
                    status: format!("查询失败: {}", e),
                    success: false,
                    is_check: true,
                });
            }
        });
    }

    /// 同步系统时间（查询 + 设置）
    fn start_sync_thread(&mut self) {
        self.is_syncing = true;
        self.sync_status = "同步中...".to_string();
        self.status_color = COLOR_TEXT_DIM;
        self.ntp_time = None;
        self.time_diff = None;

        let (tx, rx) = channel();
        self.sync_receiver = Some(rx);

        thread::spawn(move || {
            perform_sync(tx);
        });
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// 世界时钟表盘
// ═══════════════════════════════════════════════════════════════════════════════

fn draw_world_clock(
    ui: &mut egui::Ui,
    local_time: &DateTime<Local>,
    max_width: f32,
    cache: &mut Option<([i32; 2], u32, Vec<egui::Shape>)>,
) {
    let radius = CLOCK_RADIUS;
    let clock_size = radius * 2.0 + 40.0;
    let (clock_rect, _) =
        ui.allocate_exact_size(egui::vec2(max_width, clock_size), egui::Sense::hover());
    let center = clock_rect.center();
    let painter = ui.painter();

    // ── 日夜渐变背景（按小时缓存，避免每帧重算）──
    let center_key = [center.x as i32, center.y as i32];
    let current_hour = local_time.hour();
    let cache_valid = cache
        .as_ref()
        .map(|(ck, ch, _)| *ck == center_key && *ch == current_hour)
        .unwrap_or(false);

    if cache_valid {
        // 重用缓存的形状
        for shape in &cache.as_ref().unwrap().2 {
            painter.add(shape.clone());
        }
    } else {
        // 重新计算24片日夜渐变扇形
        let r = radius * 0.92;
        let slices = 24;
        let seg_per_slice = 8;
        let mut shapes = Vec::with_capacity(slices);

        for i in 0..slices {
            let hour = (i + 6) % 24;
            let angle_start = (i as f32 / slices as f32) * std::f32::consts::TAU;
            let angle_end = ((i + 1) as f32 / slices as f32) * std::f32::consts::TAU;

            let hour_angle = (hour as f32 / 24.0) * std::f32::consts::TAU;
            let day_factor = -hour_angle.cos();

            let color = if day_factor >= 0.0 {
                let alpha = (day_factor * 22.0) as u8;
                Color32::from_rgba_unmultiplied(255, 255, 255, alpha)
            } else {
                let alpha = (-day_factor * 30.0) as u8;
                Color32::from_rgba_unmultiplied(0, 0, 0, alpha)
            };

            let mut pts = vec![center];
            for j in 0..=seg_per_slice {
                let t = j as f32 / seg_per_slice as f32;
                let a = angle_start + t * (angle_end - angle_start);
                pts.push(egui::pos2(center.x + r * a.sin(), center.y - r * a.cos()));
            }
            let shape = egui::Shape::convex_polygon(pts, color, Stroke::NONE);
            painter.add(shape.clone());
            shapes.push(shape);
        }
        *cache = Some((center_key, current_hour, shapes));
    }

    // 表盘外圈 (Apple 风格：细线、高透明)
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(160, 165, 175, 40)),
    );

    // 刻度线 (Apple 风格：仅小时刻度，更细更短)
    for i in 0..60 {
        let angle = (i as f32 / 60.0) * std::f32::consts::TAU;
        let is_hour = i % 5 == 0;
        if !is_hour {
            continue; // Apple 风格：只画小时刻度
        }
        let outer_r = radius * 0.98;
        let inner_r = radius * 0.93;
        let color = Color32::from_rgba_unmultiplied(140, 145, 155, 50);

        let p1 = egui::pos2(
            center.x + inner_r * angle.sin(),
            center.y - inner_r * angle.cos(),
        );
        let p2 = egui::pos2(
            center.x + outer_r * angle.sin(),
            center.y - outer_r * angle.cos(),
        );
        painter.line_segment([p1, p2], Stroke::new(1.0_f32, color));
    }

    // 小时数字 (24小时表盘)
    // 9点钟位置 = 1点，顺时针 1→24
    // 右半部 (6-18) = 白天，外圈大号
    // 左半部 (19-24, 1-5) = 夜晚，内圈小号
    for h in 1..=24u32 {
        // 角度偏移: +18h 使 6点在顶部、1点在 9 点钟位置
        let angle = ((h as f32 + 18.0) / 24.0) * std::f32::consts::TAU;
        let is_daytime = (6..=18).contains(&h); // 右半 = 白天

        let nr = radius * 0.84; // 统一外圈
        let font_size = 16.0; // 统一字号
        let color = if is_daytime {
            Color32::from_rgb(200, 205, 215) // 白天数字更亮
        } else {
            Color32::from_rgb(140, 145, 155) // 夜晚数字更暗
        };

        let pos = egui::pos2(center.x + nr * angle.sin(), center.y - nr * angle.cos());
        painter.text(
            pos,
            egui::Align2::CENTER_CENTER,
            format!("{}", h),
            egui::FontId::proportional(font_size),
            color,
        );
    }

    // 三个时区指针
    let h = local_time.hour();
    let m = local_time.minute();
    let s = local_time.second();
    draw_timezone_hand(painter, center, radius, h, m, s, "北京", true);

    let ny = local_time.with_timezone(&TZ_NEW_YORK);
    draw_timezone_hand(
        painter,
        center,
        radius,
        ny.hour(),
        ny.minute(),
        ny.second(),
        "纽约",
        false,
    );

    let ld = local_time.with_timezone(&TZ_LONDON);
    draw_timezone_hand(
        painter,
        center,
        radius,
        ld.hour(),
        ld.minute(),
        ld.second(),
        "伦敦",
        false,
    );

    // 中心圆点 (Apple 风格：纯白、小巧)
    painter.circle_filled(center, 4.0, Color32::from_rgb(220, 225, 230));
    painter.circle_filled(center, 1.5, Color32::from_rgba_unmultiplied(0, 0, 0, 40));
}

#[allow(clippy::too_many_arguments)]
fn draw_timezone_hand(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    hour: u32,
    minute: u32,
    second: u32,
    label: &str,
    is_local: bool,
) {
    // 时针角度：+18h 偏移使 6点在顶部
    let h_frac = hour as f32 + minute as f32 / 60.0 + second as f32 / 3600.0;
    let angle = ((h_frac + 18.0) / 24.0) * std::f32::consts::TAU;

    // ── 日夜配色（指针 + 标签共用） ──
    let is_daytime = (6..18).contains(&hour);
    let hand_color = if is_daytime {
        Color32::from_rgb(220, 225, 235) // 白天：白色指针
    } else {
        Color32::from_rgb(170, 175, 185) // 夜晚：浅灰指针（加重可见度）
    };

    // ── 标签配色 ──
    let local_blue = Color32::from_rgb(66, 133, 244);
    let (label_bg, label_text_color) = if is_local {
        // 本地：蓝色背景 + 白色文字（与立即同步按钮同色）
        (local_blue, Color32::WHITE)
    } else if is_daytime {
        (
            Color32::from_rgb(235, 238, 242),
            Color32::from_rgb(80, 85, 95),
        )
    } else {
        (
            Color32::from_rgb(70, 75, 85),
            Color32::from_rgb(230, 235, 240),
        )
    };

    // ── 标签放在指针末端 ──
    let label_r = radius * 0.62;
    let label_pos = egui::pos2(
        center.x + label_r * angle.sin(),
        center.y - label_r * angle.cos(),
    );

    let font = egui::FontId::proportional(13.0);
    let galley = painter.layout_no_wrap(label.to_string(), font.clone(), label_text_color);
    let pill_w = galley.size().x + 14.0;
    let pill_h = galley.size().y + 8.0;

    // ── 指针线段：从圆心到标签近端边缘 ──
    let hand_len = label_r - pill_w / 2.0;
    let tip = egui::pos2(
        center.x + hand_len * angle.sin(),
        center.y - hand_len * angle.cos(),
    );
    painter.line_segment([center, tip], Stroke::new(1.0_f32, hand_color));

    // 旋转角度：将时钟角度转换为屏幕方向角度（差 π/2）
    // 时钟角度: 0=12点, π/2=3点; 屏幕方向: 0=右, -π/2=上
    let dir_angle = angle - std::f32::consts::FRAC_PI_2;
    // 左半圆翻转 180° 保证文字不倒置（文字始终可读）
    let text_angle = if dir_angle.cos() < 0.0 {
        dir_angle + std::f32::consts::PI
    } else {
        dir_angle
    };

    // ── 绘制旋转的药丸背景 ──
    // 构造旋转的圆角矩形路径
    let pill_rr = pill_h / 2.0; // 半圆端的半径
    let half_w = pill_w / 2.0;
    let sin_a = text_angle.sin();
    let cos_a = text_angle.cos();

    // 将本地坐标旋转到世界坐标的辅助函数
    let rotate_pt = |lx: f32, ly: f32| -> egui::Pos2 {
        egui::pos2(
            label_pos.x + lx * cos_a - ly * sin_a,
            label_pos.y + lx * sin_a + ly * cos_a,
        )
    };

    // 用多段线逼近圆角矩形
    let segments = 8; // 每个半圆端的分段数
    let mut pill_points: Vec<egui::Pos2> = Vec::with_capacity(segments * 2 + 4);

    // 右半圆 (从上到下)
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let theta = -std::f32::consts::FRAC_PI_2 + t * std::f32::consts::PI;
        let lx = (half_w - pill_rr) + pill_rr * theta.cos();
        let ly = pill_rr * theta.sin();
        pill_points.push(rotate_pt(lx, ly));
    }

    // 左半圆 (从下到上)
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let theta = std::f32::consts::FRAC_PI_2 + t * std::f32::consts::PI;
        let lx = -(half_w - pill_rr) + pill_rr * theta.cos();
        let ly = pill_rr * theta.sin();
        pill_points.push(rotate_pt(lx, ly));
    }

    painter.add(egui::Shape::convex_polygon(
        pill_points,
        label_bg,
        Stroke::NONE,
    ));

    // ── 绘制旋转文字 ──
    // TextShape 的 pos 是文字左上角，需从中心偏移
    let galley_w = galley.size().x;
    let text_offset_x = -galley_w / 2.0;
    let text_offset_y = -galley.size().y / 2.0;
    let text_pos = egui::pos2(
        label_pos.x + text_offset_x * cos_a - text_offset_y * sin_a,
        label_pos.y + text_offset_x * sin_a + text_offset_y * cos_a,
    );

    let mut text_shape = egui::epaint::TextShape::new(text_pos, galley, label_text_color);
    text_shape.angle = text_angle;

    painter.add(egui::Shape::Text(text_shape));
}

fn get_weekday_str(weekday: chrono::Weekday) -> &'static str {
    match weekday {
        chrono::Weekday::Mon => "周一",
        chrono::Weekday::Tue => "周二",
        chrono::Weekday::Wed => "周三",
        chrono::Weekday::Thu => "周四",
        chrono::Weekday::Fri => "周五",
        chrono::Weekday::Sat => "周六",
        chrono::Weekday::Sun => "周日",
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// 后台同步
// ═══════════════════════════════════════════════════════════════════════════════

fn perform_sync(tx: Sender<SyncResult>) {
    let result = match clock::measure(5) {
        Ok(m) => match clock::adjust_system_time(m.offset_ms) {
            Ok(now) => {
                clock::log(&format!("gui SET {}", m.summary()));
                SyncResult {
                    ntp_time: Some(now),
                    diff: Some(0), // 刚同步完，误差视为 0
                    status: format!("同步成功（校正 {:+}ms，±{}ms）", m.offset_ms, m.err_ms),
                    success: true,
                    is_check: false,
                }
            }
            Err(e) => SyncResult {
                ntp_time: Some(network_now(m.offset_ms)),
                diff: Some(m.offset_ms),
                status: format!("设置失败: {}", e),
                success: false,
                is_check: false,
            },
        },
        Err(e) => SyncResult {
            ntp_time: None,
            diff: None,
            status: format!("网络错误: {}", e),
            success: false,
            is_check: false,
        },
    };
    let _ = tx.send(result);
}

/// 本地时间 + 偏差 = 当前网络时间
fn network_now(offset_ms: i64) -> DateTime<Local> {
    Local::now() + chrono::Duration::milliseconds(offset_ms)
}

fn is_admin() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }

        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut _),
            size,
            &mut size,
        )
        .is_ok()
            && elevation.TokenIsElevated != 0;

        // 关闭 token handle，避免资源泄漏
        let _ = CloseHandle(token);

        result
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// 样式
// ═══════════════════════════════════════════════════════════════════════════════

fn configure_style(ctx: &egui::Context) {
    let mut style = (*ctx.global_style()).clone();

    style.text_styles.insert(
        egui::TextStyle::Body,
        FontId::new(14.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        FontId::new(14.0, FontFamily::Proportional),
    );

    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, COLOR_TEXT);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, COLOR_TEXT);

    ctx.set_global_style(style);

    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "main".to_owned(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/NotoSansSC-Regular.ttf"))
            .into(),
    );
    fonts.font_data.insert(
        "mono".to_owned(),
        egui::FontData::from_static(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")).into(),
    );

    fonts.families.insert(
        FontFamily::Proportional,
        vec!["main".to_owned(), "mono".to_owned()],
    );
    fonts.families.insert(
        FontFamily::Monospace,
        vec!["mono".to_owned(), "main".to_owned()],
    );

    ctx.set_fonts(fonts);
}

/// 播放 Windows 系统告警音（循环5次，支持取消）
/// 直接调用 Win32 MessageBeep，无子进程开销，即时响应
fn play_alarm_sound(cancel: &AtomicBool) {
    // 直接链接 kernel32.dll Beep，无子进程开销
    unsafe extern "system" {
        fn Beep(dwFreq: u32, dwDuration: u32) -> i32;
    }
    let pattern = [(880u32, 200u32), (1100, 200), (880, 300)];
    for _ in 0..5 {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        for (freq, dur) in pattern {
            unsafe {
                Beep(freq, dur);
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// 入口
// ═══════════════════════════════════════════════════════════════════════════════

/// 在多个候选目录查找用户自定义背景图
/// 搜索顺序：① exe 同目录  ② 当前工作目录
/// 支持文件名：sky_bg.png / sky_bg.jpg / sky_bg.jpeg
fn find_external_bg() -> Option<std::path::PathBuf> {
    let names = ["sky_bg.png", "sky_bg.jpg", "sky_bg.jpeg"];

    // ① exe 同目录（最常见：把图片放到 exe 旁）
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in names {
                let p = dir.join(name);
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }

    // ② 当前工作目录（从终端/快捷方式启动时的目录）
    if let Ok(cwd) = std::env::current_dir() {
        for name in names {
            let p = cwd.join(name);
            if p.exists() {
                return Some(p);
            }
        }
    }

    None
}

/// 生成 32×32 时钟图标（深蓝背景 + 白色表盘边框 + 两根指针）
fn generate_app_icon() -> egui::viewport::IconData {
    let size = 32u32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let cx = 15.5f32;
    let cy = 15.5f32;
    let r = 14.0f32;

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = fx - cx;
            let dy = fy - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let i = ((y * size + x) * 4) as usize;

            if dist > r + 1.0 {
                continue; // 圆外透明
            }

            let inside = dist < r - 1.0;
            if inside {
                // 深蓝背景
                rgba[i] = 22;
                rgba[i + 1] = 28;
                rgba[i + 2] = 45;
                rgba[i + 3] = 230;

                // 时针：指向 10 点（-150° 从 3 点顺时针 = 从正上方 -60°）
                let h_angle = -std::f32::consts::FRAC_PI_2 - std::f32::consts::PI / 3.0;
                let (hcos, hsin) = (h_angle.cos(), h_angle.sin());
                let h_len = r * 0.52;
                let perp = (dx * (-hsin) + dy * hcos).abs();
                let along = dx * hcos + dy * hsin;
                if perp < 1.2 && along >= -1.0 && along <= h_len {
                    rgba[i] = 240;
                    rgba[i + 1] = 243;
                    rgba[i + 2] = 255;
                    rgba[i + 3] = 255;
                    continue;
                }

                // 分针：指向 2 点（60° 从正上方）
                let m_angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI / 3.0;
                let (mcos, msin) = (m_angle.cos(), m_angle.sin());
                let m_len = r * 0.72;
                let perp2 = (dx * (-msin) + dy * mcos).abs();
                let along2 = dx * mcos + dy * msin;
                if perp2 < 0.9 && along2 >= -1.0 && along2 <= m_len {
                    rgba[i] = 240;
                    rgba[i + 1] = 243;
                    rgba[i + 2] = 255;
                    rgba[i + 3] = 255;
                    continue;
                }

                // 中心圆点
                if dist < 2.2 {
                    rgba[i] = 255;
                    rgba[i + 1] = 255;
                    rgba[i + 2] = 255;
                    rgba[i + 3] = 255;
                }
            } else {
                // 表盘外圈（抗锯齿）
                let edge = ((r + 1.0 - dist) / 1.5).clamp(0.0, 1.0);
                rgba[i] = 180;
                rgba[i + 1] = 195;
                rgba[i + 2] = 220;
                rgba[i + 3] = (edge * 210.0) as u8;
            }
        }
    }

    egui::viewport::IconData {
        rgba,
        width: size,
        height: size,
    }
}

fn main() -> Result<(), eframe::Error> {
    // 带参数时走命令行模式（--sync / --check / --install / --uninstall），不打开界面
    if let Some(code) = clock::run_cli() {
        std::process::exit(code);
    }
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([900.0, 520.0])
            .with_min_inner_size([780.0, 490.0])
            .with_resizable(true)
            .with_decorations(true)
            .with_title("时间同步")
            .with_icon(std::sync::Arc::new(generate_app_icon())),
        ..Default::default()
    };

    eframe::run_native(
        "时间同步",
        options,
        Box::new(|cc| {
            configure_style(&cc.egui_ctx);
            Ok(Box::new(TimeSyncApp::default()))
        }),
    )
}
