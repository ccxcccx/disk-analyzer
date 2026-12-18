//! 磁盘分析清理工具 —— 图形界面。
//!
//! 三段式流程与命令行版一致：只读扫描 → 在表格里逐项勾选 → 确认后删除。
//! 扫描与删除都在后台线程执行，界面只轮询进度，不阻塞。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
mod theme;

use core::{
    delete_items, human_size, parse_size, scan, DeleteOutcome, Kind, PlanItem, Progress, Risk,
    ScanOptions, ScanResult,
};
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use theme::Palette;

fn main() -> eframe::Result<()> {
    // 自检模式：`disk-analyzer-gui --selftest <目录>` 走一遍扫描逻辑并打印结果，
    // 便于在没有图形环境时验证核心功能。
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--selftest" {
        let with_delete = args.iter().any(|a| a == "--delete");
        selftest(&args[2], with_delete);
        return Ok(());
    }
    // 调试用：`--scan <目录>` 启动后自动扫描该目录，方便验证界面。
    let auto_scan = if args.len() >= 3 && args[1] == "--scan" {
        Some(args[2].clone())
    } else {
        None
    };
    // `--check-all` 扫描完成后预勾选所有候选，用于验证勾选态界面。
    let check_all = args.iter().any(|a| a == "--check-all");
    // `--dark` 以深色主题启动。
    let dark = args.iter().any(|a| a == "--dark");
    // `--tab overview|plan|result` 指定启动后停在哪一页（配合 --scan 做截图验证）。
    let start_tab = args
        .iter()
        .position(|a| a == "--tab")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| match s.as_str() {
            "overview" => Some(Tab::Overview),
            "plan" => Some(Tab::Plan),
            "result" => Some(Tab::Result),
            _ => None,
        });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([900.0, 560.0])
            .with_title("磁盘分析清理工具"),
        ..Default::default()
    };
    eframe::run_native(
        "磁盘分析清理工具",
        options,
        Box::new(move |cc| {
            Ok(Box::new(App::new(cc, auto_scan, start_tab, check_all, dark)))
        }),
    )
}

enum Job {
    None,
    Scanning {
        rx: Receiver<Option<ScanResult>>,
        progress: Arc<Progress>,
        cancel: Arc<AtomicBool>,
        started: Instant,
    },
    Deleting {
        rx: Receiver<DeleteOutcome>,
        started: Instant,
    },
}

struct DeleteConfirm {
    count: usize,
    bytes: u64,
    permanent: bool,
}

struct App {
    root_input: String,
    min_size_text: String,
    older_enabled: bool,
    older_days: u32,
    dupes: bool,
    min_dup_text: String,
    top_n: usize,
    excludes: String,

    job: Job,
    result: Option<ScanResult>,
    outcome: Option<DeleteOutcome>,
    status: String,

    tab: Tab,
    risk_filter: [bool; 3],
    search: String,
    confirm: Option<DeleteConfirm>,
    dark: bool,
    /// 启动时若带 `--scan`，在第一帧自动触发扫描。
    auto_scan: Option<String>,
    /// 用 `--tab` 指定了起始页时不自动跳转。
    keep_tab: Option<Tab>,
    /// `--check-all`：扫描完成后预勾选全部候选。
    check_all: bool,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Overview,
    Plan,
    Result,
}

impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        auto_scan: Option<String>,
        start_tab: Option<Tab>,
        check_all: bool,
        dark: bool,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, dark);
        theme::apply_typography(&cc.egui_ctx);

        let app = Self {
            root_input: auto_scan.clone().unwrap_or_else(default_root),
            min_size_text: "50 MB".into(),
            older_enabled: false,
            older_days: 365,
            dupes: false,
            min_dup_text: "1 MB".into(),
            top_n: 20,
            excludes: String::new(),

            job: Job::None,
            result: None,
            outcome: None,
            status: "选择目录后点击「开始扫描」。扫描只读取信息，不会改动任何文件。".into(),

            tab: start_tab.unwrap_or(Tab::Overview),
            risk_filter: [true, true, true],
            search: String::new(),
            confirm: None,
            dark,
            auto_scan,
            keep_tab: start_tab,
            check_all,
        };
        app
    }

    fn scanning(&self) -> bool {
        matches!(self.job, Job::Scanning { .. })
    }

    fn palette(&self) -> Palette {
        theme::palette(self.dark)
    }

    fn busy(&self) -> bool {
        !matches!(self.job, Job::None)
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let root = PathBuf::from(self.root_input.trim().trim_matches('"'));
        if !root.is_dir() {
            self.status = format!("目录不存在或不可访问：{}", root.display());
            return;
        }
        let Some(min_size) = parse_size(&self.min_size_text) else {
            self.status = "最小体积格式无法识别，示例：50 MB、2 GB".into();
            return;
        };
        let Some(min_dup) = parse_size(&self.min_dup_text) else {
            self.status = "重复检测最小体积格式无法识别，示例：1 MB".into();
            return;
        };

        let mut opts = ScanOptions::new(root);
        opts.min_size = min_size;
        opts.older_than_days = self.older_enabled.then_some(self.older_days as u64);
        opts.dupes = self.dupes;
        opts.min_dup_size = min_dup;
        opts.top_n = self.top_n.max(5);
        opts.excludes = self
            .excludes
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let progress = Arc::new(Progress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let p = progress.clone();
        let c = cancel.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let res = scan(&opts, &p, &c);
            let _ = tx.send(res);
            ctx2.request_repaint();
        });

        self.result = None;
        self.outcome = None;
        self.status = "正在扫描…".into();
        self.job = Job::Scanning {
            rx,
            progress,
            cancel,
            started: Instant::now(),
        };
    }

    fn cancel_scan(&mut self) {
        if let Job::Scanning { cancel, .. } = &self.job {
            cancel.store(true, Ordering::Relaxed);
            self.status = "正在停止…".into();
        }
    }

    fn start_delete(&mut self, ctx: &egui::Context, permanent: bool) {
        let Some(res) = &self.result else { return };
        let items: Vec<PlanItem> = res.plan.iter().filter(|p| p.approved).cloned().collect();
        if items.is_empty() {
            return;
        }
        let prefixes = core::protected_prefixes();
        let (tx, rx) = channel();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let outcome = delete_items(&items, permanent, &prefixes);
            let _ = tx.send(outcome);
            ctx2.request_repaint();
        });
        self.status = if permanent {
            "正在彻底删除…".into()
        } else {
            "正在移入回收站…".into()
        };
        self.job = Job::Deleting {
            rx,
            started: Instant::now(),
        };
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let mut finished = false;
        match &self.job {
            Job::Scanning { rx, .. } => {
                if let Ok(msg) = rx.try_recv() {
                    match msg {
                        Some(mut res) => {
                            self.status = format!(
                                "扫描完成：{} 个文件，{}，用时 {:.1} 秒，生成 {} 条清理候选。",
                                res.total_files,
                                human_size(res.total_bytes),
                                res.duration.as_secs_f64(),
                                res.plan.len()
                            );
                            sort_plan(&mut res.plan);
                            if self.check_all {
                                for it in &mut res.plan {
                                    it.approved = true;
                                }
                            }
                            self.result = Some(res);
                            if self.keep_tab.is_none() {
                                self.tab = Tab::Plan;
                            }
                        }
                        None => {
                            self.status = "扫描已取消。".into();
                        }
                    }
                    finished = true;
                    ctx.request_repaint();
                }
            }
            Job::Deleting { rx, started, .. } => {
                if let Ok(outcome) = rx.try_recv() {
                    self.status = format!(
                        "删除完成：成功 {} 项，释放 {}，失败 {} 项，跳过 {} 项，用时 {:.1} 秒。",
                        outcome.deleted.len(),
                        human_size(outcome.freed),
                        outcome.failed.len(),
                        outcome.skipped.len(),
                        started.elapsed().as_secs_f64()
                    );
                    if let Some(res) = &mut self.result {
                        let gone: std::collections::HashSet<&PathBuf> =
                            outcome.deleted.iter().collect();
                        res.plan.retain(|p| !gone.contains(&p.path));
                    }
                    self.outcome = Some(outcome);
                    self.tab = Tab::Result;
                    finished = true;
                    ctx.request_repaint();
                }
            }
            Job::None => {}
        }
        if finished {
            self.job = Job::None;
        }
    }

    /// 当前应显示的计划行下标（受风险筛选与搜索影响）。
    fn visible_indices(&self) -> Vec<usize> {
        let Some(res) = &self.result else {
            return Vec::new();
        };
        let needle = self.search.trim().to_lowercase();
        res.plan
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                let ok_risk = match it.risk {
                    Risk::Low => self.risk_filter[0],
                    Risk::Medium => self.risk_filter[1],
                    Risk::High => self.risk_filter[2],
                };
                if !ok_risk {
                    return false;
                }
                if needle.is_empty() {
                    return true;
                }
                it.path
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(&needle)
                    || it.reason.to_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn selection_stats(&self) -> (usize, u64) {
        match &self.result {
            Some(res) => {
                let mut n = 0;
                let mut b = 0;
                for it in &res.plan {
                    if it.approved {
                        n += 1;
                        b += it.size;
                    }
                }
                (n, b)
            }
            None => (0, 0),
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.auto_scan.take().is_some() {
            self.start_scan(ctx);
        }
        self.poll_job(ctx);

        if self.scanning() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }

        self.top_panel(ctx);
        self.status_bar(ctx);
        self.confirm_dialog(ctx);

        let p = self.palette();
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(p.page)
                    .inner_margin(egui::Margin::symmetric(12.0, 8.0)),
            )
            .show(ctx, |ui| {
                if self.result.is_none() && !self.scanning() {
                    self.empty_state(ui);
                    return;
                }
                self.tabs(ui, &p);
                ui.add_space(6.0);
                match self.tab {
                    Tab::Overview => self.overview_tab(ui, &p),
                    Tab::Plan => self.plan_tab(ui, &p),
                    Tab::Result => self.result_tab(ui, &p),
                }
            });
    }
}

impl App {
    /// 分段式标签栏：选中项用主色底 + 白字，未选中用次级文字。
    fn tabs(&mut self, ui: &mut egui::Ui, p: &Palette) {
        egui::Frame::none()
            .fill(p.card)
            .stroke(egui::Stroke::new(1.0_f32, p.line))
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(3.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (tab, label) in [
                        (Tab::Overview, "概览"),
                        (Tab::Plan, "清理计划"),
                        (Tab::Result, "删除结果"),
                    ] {
                        let selected = self.tab == tab;
                        let (fill, ink) = if selected {
                            (p.accent, p.on_accent)
                        } else {
                            (egui::Color32::TRANSPARENT, p.secondary)
                        };
                        let btn = egui::Button::new(egui::RichText::new(label).color(ink))
                            .fill(fill)
                            .stroke(egui::Stroke::NONE)
                            .rounding(egui::Rounding::same(6.0));
                        if ui.add(btn).clicked() {
                            self.tab = tab;
                        }
                    }
                });
            });
    }
}

// ---------------------------------------------------------------------------
// 界面：顶部控制区
// ---------------------------------------------------------------------------

impl App {
    fn top_panel(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        egui::TopBottomPanel::top("controls")
            .frame(
                egui::Frame::none()
                    .fill(p.panel)
                    .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                    .stroke(egui::Stroke::new(1.0_f32, p.line)),
            )
            .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("磁盘分析清理工具")
                        .size(18.0)
                        .strong()
                        .color(p.ink),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if self.dark { "浅色" } else { "深色" };
                    if ui
                        .button(label)
                        .on_hover_text("切换主题")
                        .clicked()
                    {
                        self.dark = !self.dark;
                        theme::apply(ctx, self.dark);
                        theme::apply_typography(ctx);
                    }
                    ui.label(
                        egui::RichText::new("全部操作均在本地完成，不会上传任何数据")
                            .small()
                            .color(p.muted),
                    );
                });
            });
            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("扫描目录").color(p.secondary));
                let buttons_w = 170.0;
                let w = (ui.available_width() - buttons_w).max(200.0);
                ui.add_sized(
                    [w, 24.0],
                    egui::TextEdit::singleline(&mut self.root_input)
                        .margin(egui::vec2(8.0, 3.0)),
                );
                if ui.button("浏览…").clicked() {
                    if let Some(dir) = rfd::FileDialog::new()
                        .set_title("选择要扫描的目录")
                        .pick_folder()
                    {
                        self.root_input = dir.display().to_string();
                    }
                }
                let scanning = self.scanning();
                if scanning {
                    if ui.button("停止").clicked() {
                        self.cancel_scan();
                    }
                } else {
                    let busy = self.busy();
                    if ui
                        .add_enabled(
                            !busy,
                            theme::primary_button(&p, "开始扫描", !busy),
                        )
                        .clicked()
                    {
                        self.start_scan(ctx);
                    }
                }
            });

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("大文件阈值").color(p.secondary));
                ui.add_sized([84.0, 22.0], egui::TextEdit::singleline(&mut self.min_size_text));
                ui.add_space(6.0);

                ui.checkbox(&mut self.older_enabled, "只看");
                ui.add_enabled(
                    self.older_enabled,
                    egui::DragValue::new(&mut self.older_days).range(1..=36500),
                );
                ui.label(egui::RichText::new("天未修改").color(p.secondary));

                ui.add_space(6.0);
                ui.checkbox(&mut self.dupes, "检测重复文件");
                ui.label(egui::RichText::new("≥").color(p.secondary));
                ui.add_sized([70.0, 22.0], egui::TextEdit::singleline(&mut self.min_dup_text));

                ui.add_space(6.0);
                ui.label(egui::RichText::new("排行榜").color(p.secondary));
                ui.add(egui::DragValue::new(&mut self.top_n).range(5..=200));
                ui.label(egui::RichText::new("条").color(p.secondary));

                ui.add_space(6.0);
                ui.label(egui::RichText::new("排除").color(p.secondary));
                ui.add_sized(
                    [180.0, 22.0],
                    egui::TextEdit::singleline(&mut self.excludes)
                        .hint_text("如 .git, node_modules"),
                );
            });

            if let Job::Scanning {
                progress, started, ..
            } = &self.job
            {
                ui.add_space(8.0);
                let files = progress.files.load(Ordering::Relaxed);
                let bytes = progress.bytes.load(Ordering::Relaxed);
                let phase = progress.phase_text();
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().color(p.accent_text));
                    ui.label(
                        egui::RichText::new(format!(
                            "{}：{} 个文件，已统计 {}，用时 {:.0} 秒",
                            phase,
                            files,
                            human_size(bytes),
                            started.elapsed().as_secs_f64()
                        ))
                        .color(p.secondary),
                    );
                });
                // 不知道总量，用已读目录数做不确定进度条。
                let dirs = progress.dirs.load(Ordering::Relaxed) as f32;
                ui.add(
                    egui::ProgressBar::new((dirs / (dirs + 400.0)).min(0.95))
                        .fill(p.accent)
                        .desired_height(6.0)
                        .desired_width(f32::INFINITY),
                );
            }
            ui.add_space(2.0);
        });
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        egui::TopBottomPanel::bottom("status")
            .exact_height(28.0)
            .frame(
                egui::Frame::none()
                    .fill(p.panel)
                    .inner_margin(egui::Margin::symmetric(12.0, 6.0))
                    .stroke(egui::Stroke::new(1.0_f32, p.line)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    if self.busy() {
                        ui.add(egui::Spinner::new().color(p.accent_text).size(12.0));
                    }
                    ui.label(egui::RichText::new(&self.status).small().color(p.secondary));
                });
            });
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        ui.add_space(50.0);
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new("先选一个目录，扫描看看")
                    .size(22.0)
                    .strong()
                    .color(p.ink),
            );
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(
                    "扫描是只读的：只统计体积、识别临时文件和重复文件，不会删除或修改任何东西。",
                )
                .color(p.secondary),
            );
            ui.add_space(20.0);

            let steps = [
                ("1", "选择目录并设置阈值"),
                ("2", "扫描后在「清理计划」里逐项勾选"),
                ("3", "确认删除 —— 默认送入回收站，可以还原"),
            ];
            let width = 380.0;
            ui.allocate_ui_with_layout(
                egui::vec2(width, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    theme::card_frame(&p).show(ui, |ui| {
                        ui.set_width(width - 24.0);
                        ui.vertical(|ui| {
                            for (n, text) in steps {
                                ui.horizontal(|ui| {
                                    badge_number(ui, &p, n);
                                    ui.label(egui::RichText::new(text).color(p.ink));
                                });
                                ui.add_space(6.0);
                            }
                        });
                    });
                },
            );

            ui.add_space(20.0);
            if ui
                .add(theme::primary_button(&p, "浏览目录…", true))
                .clicked()
            {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.root_input = dir.display().to_string();
                }
            }
        });
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        let Some(confirm) = &mut self.confirm else {
            return;
        };
        let mut open = true;
        let mut do_delete = false;
        let mut cancel = false;
        let mut permanent_now = confirm.permanent;
        egui::Window::new(egui::RichText::new("确认删除").strong())
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .frame(
                egui::Frame::none()
                    .fill(p.card)
                    .stroke(egui::Stroke::new(1.0_f32, p.line))
                    .rounding(egui::Rounding::same(10.0))
                    .shadow(p.shadow)
                    .inner_margin(egui::Margin::same(16.0)),
            )
            .show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.label(
                    egui::RichText::new(format!(
                        "{} {} 项，共 {}。",
                        if permanent_now { "彻底删除" } else { "移入回收站" },
                        confirm.count,
                        human_size(confirm.bytes)
                    ))
                    .size(15.0)
                    .color(p.ink),
                );
                ui.add_space(8.0);
                let (tint, ink, text) = if permanent_now {
                    (
                        p.risk_bg[2],
                        p.danger_text,
                        "彻底删除无法恢复，请确认这些文件确实不再需要。",
                    )
                } else {
                    (
                        p.risk_bg[0],
                        p.risk[0],
                        "文件会进入回收站，空间在清空回收站后才真正释放。",
                    )
                };
                egui::Frame::none()
                    .fill(tint)
                    .rounding(egui::Rounding::same(6.0))
                    .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(text).color(ink));
                    });
                ui.add_space(10.0);
                ui.checkbox(&mut permanent_now, "彻底删除（不经过回收站）");
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    let btn = theme::danger_button(
                        &p,
                        format!("确认删除这 {} 项", confirm.count),
                        true,
                    );
                    if ui.add(btn).clicked() {
                        do_delete = true;
                    }
                });
            });
        confirm.permanent = permanent_now;
        if cancel || !open {
            self.confirm = None;
            return;
        }
        if do_delete {
            self.confirm = None;
            self.start_delete(ctx, permanent_now);
        }
    }
}

// ---------------------------------------------------------------------------
// 界面：各标签页
// ---------------------------------------------------------------------------

impl App {
    fn overview_tab(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let Some(res) = &self.result else {
            ui.label("暂无扫描结果。");
            return;
        };

        let plan_total: u64 = res.plan.iter().map(|p| p.size).sum();
        let total = res.total_bytes.max(1);
        let reclaim_frac = (plan_total as f32 / total as f32).clamp(0.0, 1.0);

        ui.horizontal_wrapped(|ui| {
            stat_card(ui, p, "总占用", &human_size(res.total_bytes), None);
            stat_card(ui, p, "文件", &res.total_files.to_string(), None);
            stat_card(ui, p, "目录", &res.total_dirs.to_string(), None);
            stat_card(
                ui,
                p,
                "清理候选",
                &res.plan.len().to_string(),
                Some(p.accent_text),
            );
            stat_card(
                ui,
                p,
                "候选合计",
                &human_size(plan_total),
                Some(p.accent_text),
            );
            if res.errors > 0 {
                stat_card(
                    ui,
                    p,
                    "读取失败",
                    &res.errors.to_string(),
                    Some(p.danger_text),
                );
            }
            if res.skipped_reparse > 0 {
                stat_card(ui, p, "跳过链接", &res.skipped_reparse.to_string(), None);
            }
        });

        ui.add_space(8.0);
        egui::Frame::none()
            .fill(p.card)
            .stroke(egui::Stroke::new(1.0_f32, p.line))
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::symmetric(12.0, 10.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("可释放占比")
                            .small()
                            .color(p.muted),
                    );
                    ui.label(
                        egui::RichText::new(format!("{:.1}%", reclaim_frac * 100.0))
                            .strong()
                            .color(p.ink),
                    );
                });
                ui.add_space(4.0);
                theme::proportion_bar(ui, p, reclaim_frac, ui.available_width());
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(format!(
                        "扫描根目录：{}",
                        res.root.display()
                    ))
                    .small()
                    .color(p.muted),
                );
            });

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(10.0);
                // 左右两栏：左栏是「按什么分类」，右栏是「大在哪」。
                ui.columns(2, |cols| {
                    let bar_w = (cols[0].available_width() - 210.0).clamp(60.0, 320.0);

                    section_title(&mut cols[0], p, "按文件类型");
                    let max_cat = res
                        .categories
                        .iter()
                        .map(|(_, _, b)| *b)
                        .max()
                        .unwrap_or(1)
                        .max(1);
                    data_grid(&mut cols[0], p, "cats", &["类型", "文件数", "占用"], |ui| {
                        for (cat, n, b) in &res.categories {
                            ui.label(egui::RichText::new(cat).color(p.ink));
                            ui.label(
                                egui::RichText::new(n.to_string())
                                    .color(p.secondary)
                                    .monospace(),
                            );
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(human_size(*b))
                                        .color(p.ink)
                                        .monospace(),
                                );
                                theme::proportion_bar(ui, p, *b as f32 / max_cat as f32, bar_w);
                            });
                            ui.end_row();
                        }
                    });

                    cols[0].add_space(16.0);
                    section_title(
                        &mut cols[0],
                        p,
                        &format!("占用最大的扩展名 Top {}", res.top_extensions.len()),
                    );
                    let max_ext = res
                        .top_extensions
                        .iter()
                        .map(|(_, _, b)| *b)
                        .max()
                        .unwrap_or(1)
                        .max(1);
                    data_grid(&mut cols[0], p, "exts", &["扩展名", "文件数", "占用"], |ui| {
                        for (ext, n, b) in &res.top_extensions {
                            ui.label(egui::RichText::new(ext).color(p.ink));
                            ui.label(
                                egui::RichText::new(n.to_string())
                                    .color(p.secondary)
                                    .monospace(),
                            );
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(human_size(*b))
                                        .color(p.ink)
                                        .monospace(),
                                );
                                theme::proportion_bar(ui, p, *b as f32 / max_ext as f32, bar_w);
                            });
                            ui.end_row();
                        }
                    });

                    section_title(&mut cols[1], p, "占用最大的目录");
                    cols[1].label(
                        egui::RichText::new("已包含子目录的递归体积")
                            .small()
                            .color(p.muted),
                    );
                    let max_dir = res
                        .largest_dirs
                        .iter()
                        .map(|(_, b)| *b)
                        .max()
                        .unwrap_or(1)
                        .max(1);
                    for (path, b) in &res.largest_dirs {
                        cols[1].horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(human_size(*b)).color(p.ink).monospace(),
                            );
                            theme::proportion_bar(ui, p, *b as f32 / max_dir as f32, bar_w);
                        });
                        cols[1].add(
                            egui::Label::new(
                                egui::RichText::new(path.display().to_string())
                                    .small()
                                    .color(p.secondary),
                            )
                            .truncate(),
                        );
                        cols[1].add_space(4.0);
                    }

                    cols[1].add_space(12.0);
                    section_title(&mut cols[1], p, "最大的文件");
                    let max_file = res
                        .largest_files
                        .iter()
                        .map(|(_, b)| *b)
                        .max()
                        .unwrap_or(1)
                        .max(1);
                    for (path, b) in &res.largest_files {
                        cols[1].horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(human_size(*b)).color(p.ink).monospace(),
                            );
                            theme::proportion_bar(ui, p, *b as f32 / max_file as f32, bar_w);
                        });
                        cols[1].add(
                            egui::Label::new(
                                egui::RichText::new(path.display().to_string())
                                    .small()
                                    .color(p.secondary),
                            )
                            .truncate(),
                        );
                        cols[1].add_space(4.0);
                    }
                });
                ui.add_space(12.0);
            });
    }

    fn plan_tab(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let visible = self.visible_indices();
        let (sel_n, sel_b) = self.selection_stats();

        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("风险").color(p.secondary));
            for (i, label) in ["低", "中", "高"].iter().enumerate() {
                let on = self.risk_filter[i];
                let (fill, ink, stroke) = if on {
                    (p.risk_bg[i], p.risk[i], p.risk[i].gamma_multiply(0.5))
                } else {
                    (p.card, p.muted, p.line)
                };
                let btn = egui::Button::new(
                    egui::RichText::new(*label).color(ink).size(12.5).strong(),
                )
                .fill(fill)
                .stroke(egui::Stroke::new(1.0_f32, stroke))
                .rounding(egui::Rounding::same(9.0))
                .min_size(egui::vec2(30.0, 20.0));
                if ui
                    .add(btn)
                    .on_hover_text(if on { "点击隐藏该风险等级" } else { "点击显示该风险等级" })
                    .clicked()
                {
                    self.risk_filter[i] = !on;
                }
            }
            ui.add_space(6.0);
            ui.label(egui::RichText::new("搜索").color(p.secondary));
            ui.add_sized(
                [210.0, 22.0],
                egui::TextEdit::singleline(&mut self.search).hint_text("路径或依据关键字"),
            );
        });

        // 批量操作与删除分开成两行：删除按钮曾放在 horizontal_wrapped 的
        // right_to_left 子布局里，一旦前面控件把行占满，子布局分到的宽度
        // 就变成 0，按钮被裁掉看不见。
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("勾选可见").clicked() {
                if let Some(res) = &mut self.result {
                    for &i in &visible {
                        res.plan[i].approved = true;
                    }
                }
            }
            if ui.button("取消勾选").clicked() {
                if let Some(res) = &mut self.result {
                    for it in &mut res.plan {
                        it.approved = false;
                    }
                }
            }
            if ui
                .button("只勾低风险")
                .on_hover_text("勾选所有标记为「低」的候选（临时文件）")
                .clicked()
            {
                if let Some(res) = &mut self.result {
                    for it in &mut res.plan {
                        if it.risk == Risk::Low {
                            it.approved = true;
                        }
                    }
                }
            }
            if ui.button("导出计划 CSV…").clicked() {
                if let Some(res) = &self.result {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name("plan.csv")
                        .add_filter("CSV", &["csv"])
                        .save_file()
                    {
                        match write_plan_csv(&res.plan, &path) {
                            Ok(()) => self.status = format!("已导出：{}", path.display()),
                            Err(e) => self.status = format!("导出失败：{e}"),
                        }
                    }
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_delete = sel_n > 0 && !self.busy();
                let btn = theme::danger_button(
                    p,
                    format!("删除已选（{sel_n} 项，{}）", human_size(sel_b)),
                    can_delete,
                );
                // 禁用态在浅色主题下与白底几乎同色，靠边框撑出轮廓。
                let btn = if can_delete {
                    btn
                } else {
                    btn.stroke(egui::Stroke::new(1.0_f32, p.line))
                };
                if ui.add_enabled(can_delete, btn).clicked() {
                    self.confirm = Some(DeleteConfirm {
                        count: sel_n,
                        bytes: sel_b,
                        permanent: false,
                    });
                }
                if sel_n == 0 {
                    ui.label(
                        egui::RichText::new("先勾选要删除的项目")
                            .small()
                            .color(p.muted),
                    );
                } else {
                    ui.label(
                        egui::RichText::new(format!("已选 {} 项", sel_n))
                            .small()
                            .color(p.secondary),
                    );
                }
            });
        });

        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(format!(
                "共 {} 项候选，当前显示 {} 项。勾选即表示同意删除，默认送入回收站。",
                self.result.as_ref().map(|r| r.plan.len()).unwrap_or(0),
                visible.len()
            ))
            .small()
            .color(p.muted),
        );
        ui.add_space(6.0);

        let Some(res) = &mut self.result else {
            return;
        };
        if res.plan.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(
                        "没有发现候选项目。可以调低大文件阈值，或开启「N 天未修改」再扫一次。",
                    )
                    .color(p.secondary),
                );
            });
            return;
        }

        use egui_extras::{Column, TableBuilder};
        let row_h = 24.0;
        // 表格宽度必须在这里（面板上下文）算好：滚动区/表格内部的
        // available_width() 会给出无穷大或带滚动条余量的值，直接用会撑出窗口。
        let avail = ui.available_width().max(720.0);
        let spacing = ui.spacing().item_spacing.x;
        let fixed_cols = 26.0 + 80.0 + 44.0 + 176.0 + 56.0 + 120.0;
        // 7 列之间有 6 个间隙，再给纵向滚动条留 14px。
        let gaps = spacing * 6.0 + 14.0;
        let path_w = (avail - fixed_cols - gaps).clamp(140.0, 900.0);
        let table_w = path_w + fixed_cols + gaps;

        let mut new_tab = None;
        egui::Frame::none()
            .fill(p.card)
            .stroke(egui::Stroke::new(1.0_f32, p.line))
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(4.0))
            .show(ui, |ui| {
                // 用固定 id 的表格状态：窗口变窄时旧的列宽会被保留，需要每次重置，
                // 否则用户调整过一次列宽后布局就不再自适应。
                TableBuilder::new(ui)
                    .id_salt(("plan_table", table_w as i32))
                    .striped(true)
                    .resizable(true)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(26.0))
                    .column(Column::exact(80.0))
                    .column(Column::exact(44.0))
                    .column(Column::exact(path_w).clip(true))
                    .column(Column::exact(176.0).clip(true))
                    .column(Column::exact(56.0))
                    .column(Column::exact(120.0))
                    .header(26.0, |mut header| {
                        for title in ["", "占用", "类型", "路径", "判断依据", "风险", "修改时间"] {
                            header.col(|ui| {
                                let rect = ui.max_rect();
                                ui.painter().rect_filled(
                                    rect.expand2(egui::vec2(4.0, 3.0)),
                                    egui::Rounding::same(4.0),
                                    p.header_bg,
                                );
                                ui.label(
                                    egui::RichText::new(title)
                                        .strong()
                                        .size(12.5)
                                        .color(p.secondary),
                                );
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(row_h, visible.len(), |mut row| {
                            let idx = visible[row.index()];
                            let item = &mut res.plan[idx];
                            // 不用 row.set_selected()：它填的是 selection.bg_fill（深蓝），
                            // 整行文字会被盖住看不清。改成每列自己铺一层浅色底，
                            // 单元格是逐列绘制的，所以每列都要画一次才能连成整行。
                            let approved = item.approved;
                            let cell = |ui: &mut egui::Ui| {
                                if approved {
                                    ui.painter().rect_filled(
                                        ui.max_rect().expand2(egui::vec2(4.0, 4.0)),
                                        egui::Rounding::ZERO,
                                        p.row_selected,
                                    );
                                }
                            };
                            row.col(|ui| {
                                cell(ui);
                                let mut on = approved;
                                if ui.checkbox(&mut on, "").changed() {
                                    new_tab = Some((idx, on));
                                }
                            });
                            row.col(|ui| {
                                cell(ui);
                                ui.label(
                                    egui::RichText::new(human_size(item.size))
                                        .monospace()
                                        .color(p.ink),
                                );
                            });
                            row.col(|ui| {
                                cell(ui);
                                ui.label(
                                    egui::RichText::new(item.kind.label()).color(p.secondary),
                                );
                            });
                            row.col(|ui| {
                                cell(ui);
                                let text = item.path.display().to_string();
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(text.clone()).color(p.ink),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(text);
                            });
                            row.col(|ui| {
                                cell(ui);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&item.reason)
                                            .color(p.secondary)
                                            .size(13.0),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&item.reason);
                            });
                            row.col(|ui| {
                                cell(ui);
                                theme::risk_badge(ui, p, item.risk);
                            });
                            row.col(|ui| {
                                cell(ui);
                                ui.label(
                                    egui::RichText::new(item.mtime_text())
                                        .small()
                                        .color(p.muted),
                                );
                            });
                        });
                    });
            });
        if let Some((idx, on)) = new_tab {
            res.plan[idx].approved = on;
        }
    }

    fn result_tab(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let Some(outcome) = &self.outcome else {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("还没有执行过删除。").color(p.secondary));
            });
            return;
        };

        ui.horizontal_wrapped(|ui| {
            result_pill(ui, p, p.risk_bg[0], p.risk[0], &format!("成功 {} 项", outcome.deleted.len()));
            ui.label(
                egui::RichText::new(format!("释放 {}", human_size(outcome.freed)))
                    .color(p.secondary),
            );
            ui.add_space(8.0);
            if !outcome.failed.is_empty() {
                result_pill(
                    ui,
                    p,
                    p.risk_bg[2],
                    p.danger_text,
                    &format!("失败 {} 项", outcome.failed.len()),
                );
            }
            if !outcome.skipped.is_empty() {
                result_pill(
                    ui,
                    p,
                    p.risk_bg[1],
                    p.risk[1],
                    &format!("跳过 {} 项", outcome.skipped.len()),
                );
            }
        });
        ui.add_space(10.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
            if !outcome.skipped.is_empty() {
                section_title(ui, p, "跳过的项目");
                ui.label(
                    egui::RichText::new("被系统保护，或文件在扫描后被改动 / 已不存在。")
                        .small()
                        .color(p.muted),
                );
                ui.add_space(4.0);
                for (path, why) in &outcome.skipped {
                    path_line(ui, p, path, why, p.risk[1]);
                }
                ui.add_space(10.0);
            }
            if !outcome.failed.is_empty() {
                section_title(ui, p, "失败的项目");
                ui.add_space(4.0);
                for (path, why) in &outcome.failed {
                    path_line(ui, p, path, why, p.danger_text);
                }
                ui.add_space(10.0);
            }
            section_title(ui, p, "已删除");
            ui.add_space(4.0);
            for path in &outcome.deleted {
                ui.label(
                    egui::RichText::new(format!("•  {}", path.display())).color(p.secondary),
                );
            }
        });
    }
}

// ---------------------------------------------------------------------------
// 辅助
// ---------------------------------------------------------------------------

fn sort_plan(plan: &mut [PlanItem]) {
    plan.sort_by(|a, b| b.size.cmp(&a.size));
}

/// 无界面自检：扫描指定目录并打印摘要，用于构建后验证。
fn selftest(root: &str, with_delete: bool) {
    let path = PathBuf::from(root);
    let mut opts = ScanOptions::new(path);
    opts.min_size = 1 * core::MB;
    opts.min_dup_size = 64 * 1024;
    opts.dupes = true;
    opts.older_than_days = Some(1);
    let progress = Progress::default();
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    match scan(&opts, &progress, &cancel) {
        Some(res) => {
            println!("扫描根目录: {}", res.root.display());
            println!(
                "文件 {} 个，目录 {} 个，合计 {}，用时 {:.2}s，读取失败 {} 处",
                res.total_files,
                res.total_dirs,
                human_size(res.total_bytes),
                started.elapsed().as_secs_f64(),
                res.errors
            );
            println!("\n按类型:");
            for (c, n, b) in &res.categories {
                println!("  {c:<12} {n:>6} 个  {}", human_size(*b));
            }
            println!("\n最大目录:");
            for (p, b) in res.largest_dirs.iter().take(5) {
                println!("  {:>10}  {}", human_size(*b), p.display());
            }
            println!("\n清理候选 {} 条:", res.plan.len());
            for it in res.plan.iter().take(10) {
                println!(
                    "  [{:<2}] {:>10}  {:<4} {}\n        依据: {}",
                    it.risk.label(),
                    human_size(it.size),
                    it.kind.label(),
                    it.path.display(),
                    it.reason
                );
            }
            let total: u64 = res.plan.iter().map(|p| p.size).sum();
            println!("\n候选合计可释放: {}", human_size(total));

            if with_delete {
                // 只删最低风险的一类（临时文件），并混入一条系统路径验证保护。
                let mut items: Vec<PlanItem> = res
                    .plan
                    .iter()
                    .filter(|p| p.risk == Risk::Low)
                    .cloned()
                    .collect();
                items.push(PlanItem {
                    path: PathBuf::from(r"C:\Windows\notepad.exe"),
                    kind: Kind::File,
                    size: 1,
                    mtime: None,
                    category: "其他".into(),
                    reason: "保护测试".into(),
                    risk: Risk::Low,
                    approved: true,
                });
                let prefixes = core::protected_prefixes();
                let out = delete_items(&items, false, &prefixes);
                println!(
                    "\n删除结果：成功 {} 项（{}），失败 {} 项，跳过 {} 项",
                    out.deleted.len(),
                    human_size(out.freed),
                    out.failed.len(),
                    out.skipped.len()
                );
                for (p, why) in &out.skipped {
                    println!("  跳过 {}  —— {why}", p.display());
                }
                for (p, why) in &out.failed {
                    println!("  失败 {}  —— {why}", p.display());
                }
            }
        }
        None => println!("扫描被取消"),
    }
}

fn stat_card(ui: &mut egui::Ui, p: &Palette, title: &str, value: &str, tint: Option<egui::Color32>) {
    egui::Frame::none()
        .fill(p.card)
        .stroke(egui::Stroke::new(1.0_f32, p.line))
        .rounding(egui::Rounding::same(8.0))
        .inner_margin(egui::Margin::symmetric(14.0, 8.0))
        .show(ui, |ui| {
            ui.set_min_width(96.0);
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(title).small().color(p.muted));
                ui.add_space(1.0);
                ui.label(
                    egui::RichText::new(value)
                        .size(19.0)
                        .strong()
                        .color(tint.unwrap_or(p.ink)),
                );
            });
        });
}

fn section_title(ui: &mut egui::Ui, p: &Palette, text: &str) {
    ui.label(egui::RichText::new(text).size(14.5).strong().color(p.ink));
}

/// 带表头的两/三列数据网格，斑马纹与主题一致。
fn data_grid(
    ui: &mut egui::Ui,
    p: &Palette,
    id: &str,
    headers: &[&str],
    body: impl FnOnce(&mut egui::Ui),
) {
    egui::Grid::new(id)
        .num_columns(headers.len())
        .striped(true)
        .spacing([20.0, 6.0])
        .show(ui, |ui| {
            for h in headers {
                ui.label(egui::RichText::new(*h).small().strong().color(p.muted));
            }
            ui.end_row();
            body(ui);
        });
}

fn badge_number(ui: &mut egui::Ui, p: &Palette, n: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), 9.0, p.accent_soft);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        n,
        egui::FontId::proportional(11.0),
        p.accent_text,
    );
}

fn result_pill(ui: &mut egui::Ui, _p: &Palette, bg: egui::Color32, ink: egui::Color32, text: &str) {
    egui::Frame::none()
        .fill(bg)
        .rounding(egui::Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(9.0, 2.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(ink).size(12.5).strong());
        });
}

fn path_line(
    ui: &mut egui::Ui,
    p: &Palette,
    path: &std::path::Path,
    why: &str,
    ink: egui::Color32,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("•").color(ink));
        ui.label(egui::RichText::new(path.display().to_string()).color(p.ink));
        ui.label(egui::RichText::new(format!("— {why}")).small().color(ink));
    });
}

fn default_root() -> String {
    #[cfg(windows)]
    {
        if let Ok(home) = std::env::var("USERPROFILE") {
            return home;
        }
    }
    std::env::var("HOME").unwrap_or_else(|_| ".".into())
}

/// 尽量选用带中文字形的系统字体，否则界面里的中文会显示成方框。
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    #[cfg(windows)]
    let candidates = [
        r"C:\Windows\Fonts\Deng.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyhbd.ttc",
    ];
    #[cfg(not(windows))]
    let candidates = [
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/System/Library/Fonts/PingFang.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(bytes));
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .insert(0, "cjk".to_owned());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
}

/// 导出与命令行版同格式的 plan.csv（UTF-8 BOM，Excel 直接打开不乱码）。
fn write_plan_csv(plan: &[PlanItem], path: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(b"\xEF\xBB\xBF")?;
    writeln!(
        f,
        "path,kind,size,size_h,mtime,category,reason,risk,delete"
    )?;
    for it in plan {
        let esc = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
        writeln!(
            f,
            "{},{},{},{},{},{},{},{},{}",
            esc(&it.path.display().to_string()),
            if it.kind == Kind::Dir { "dir" } else { "file" },
            it.size,
            esc(&human_size(it.size)),
            it.mtime_text(),
            esc(&it.category),
            esc(&it.reason),
            it.risk.label(),
            if it.approved { "yes" } else { "no" }
        )?;
    }
    f.flush()
}
