//! 磁盘分析清理工具 —— 图形界面。
//!
//! 三段式流程与命令行版一致：只读扫描 → 在表格里逐项勾选 → 确认后删除。
//! 扫描与删除都在后台线程执行，界面只轮询进度，不阻塞。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;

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
        Box::new(move |cc| Ok(Box::new(App::new(cc, auto_scan)))),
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
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Overview,
    Plan,
    Result,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, auto_scan: Option<String>) -> Self {
        install_fonts(&cc.egui_ctx);
        let dark = true;
        apply_theme(&cc.egui_ctx, dark);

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

            tab: Tab::Overview,
            risk_filter: [true, true, true],
            search: String::new(),
            confirm: None,
            dark,
            auto_scan,
        };
        app
    }

    fn scanning(&self) -> bool {
        matches!(self.job, Job::Scanning { .. })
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
                            self.result = Some(res);
                            self.tab = Tab::Plan;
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

        egui::CentralPanel::default().show(ctx, |ui| {
            if self.result.is_none() && !self.scanning() {
                self.empty_state(ui);
                return;
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, Tab::Overview, "概览");
                ui.selectable_value(&mut self.tab, Tab::Plan, "清理计划");
                ui.selectable_value(&mut self.tab, Tab::Result, "删除结果");
            });
            ui.separator();
            match self.tab {
                Tab::Overview => self.overview_tab(ui),
                Tab::Plan => self.plan_tab(ui),
                Tab::Result => self.result_tab(ui),
            }
        });
    }
}

// ---------------------------------------------------------------------------
// 界面：顶部控制区
// ---------------------------------------------------------------------------

impl App {
    fn top_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("controls").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("磁盘分析清理工具");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if self.dark { "浅色" } else { "深色" };
                    if ui
                        .button(label)
                        .on_hover_text("切换主题")
                        .clicked()
                    {
                        self.dark = !self.dark;
                        apply_theme(ctx, self.dark);
                    }
                    ui.label(
                        egui::RichText::new("全部操作均在本地完成，不会上传任何数据")
                            .small()
                            .weak(),
                    );
                });
            });
            ui.add_space(4.0);

            ui.horizontal(|ui| {
                ui.label("扫描目录：");
                let buttons_w = 160.0;
                let w = (ui.available_width() - buttons_w).max(200.0);
                ui.add_sized(
                    [w, 22.0],
                    egui::TextEdit::singleline(&mut self.root_input),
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
                } else if ui
                    .add_enabled(!self.busy(), egui::Button::new("开始扫描"))
                    .clicked()
                {
                    self.start_scan(ctx);
                }
            });

            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("大文件阈值");
                ui.add_sized([80.0, 20.0], egui::TextEdit::singleline(&mut self.min_size_text));
                ui.separator();

                ui.checkbox(&mut self.older_enabled, "只看");
                ui.add_enabled(
                    self.older_enabled,
                    egui::DragValue::new(&mut self.older_days).range(1..=36500),
                );
                ui.label("天未修改");

                ui.separator();
                ui.checkbox(&mut self.dupes, "检测重复文件");
                ui.label("≥");
                ui.add_sized([66.0, 20.0], egui::TextEdit::singleline(&mut self.min_dup_text));

                ui.separator();
                ui.label("排行榜");
                ui.add(egui::DragValue::new(&mut self.top_n).range(5..=200));
                ui.label("条");

                ui.separator();
                ui.label("排除");
                ui.add_sized(
                    [180.0, 20.0],
                    egui::TextEdit::singleline(&mut self.excludes)
                        .hint_text("如 .git, node_modules"),
                );
            });

            if let Job::Scanning {
                progress, started, ..
            } = &self.job
            {
                ui.add_space(4.0);
                let files = progress.files.load(Ordering::Relaxed);
                let bytes = progress.bytes.load(Ordering::Relaxed);
                let phase = progress.phase_text();
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "{}：{} 个文件，已统计 {}，用时 {:.0} 秒",
                        phase,
                        files,
                        human_size(bytes),
                        started.elapsed().as_secs_f64()
                    ));
                });
                // 不知道总量，用“已经读到的字节”做不确定进度条。
                let p = progress.dirs.load(Ordering::Relaxed) as f32;
                ui.add(
                    egui::ProgressBar::new((p / (p + 400.0)).min(0.95))
                        .desired_height(6.0)
                        .desired_width(f32::INFINITY),
                );
            }
            ui.add_space(6.0);
        });
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if self.busy() {
                    ui.spinner();
                }
                ui.label(egui::RichText::new(&self.status).small());
            });
            ui.add_space(2.0);
        });
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.heading("先选一个目录，扫描看看");
            ui.add_space(8.0);
            ui.label(
                "扫描是只读的：只统计体积、识别临时文件和重复文件，不会删除或修改任何东西。",
            );
            ui.add_space(16.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label("1. 选择目录并设置阈值");
                ui.label("2. 扫描后在「清理计划」里逐项勾选");
                ui.label("3. 确认删除 —— 默认送入回收站，可以还原");
            });
            ui.add_space(20.0);
            if ui.button("浏览目录…").clicked() {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.root_input = dir.display().to_string();
                }
            }
        });
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &mut self.confirm else {
            return;
        };
        let mut open = true;
        let mut do_delete = false;
        let mut cancel = false;
        let mut permanent_now = confirm.permanent;
        egui::Window::new("确认删除")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "即将 {} {} 项，共 {}。",
                    if permanent_now { "彻底删除" } else { "移入回收站" },
                    confirm.count,
                    human_size(confirm.bytes)
                ));
                ui.add_space(6.0);
                if permanent_now {
                    ui.colored_label(
                        egui::Color32::from_rgb(0xe5, 0x39, 0x35),
                        "彻底删除无法恢复，请确认这些文件确实不再需要。",
                    );
                } else {
                    ui.colored_label(
                        egui::Color32::from_rgb(0x4c, 0xaf, 0x50),
                        "文件会进入回收站，空间在清空回收站后才真正释放。",
                    );
                }
                ui.add_space(6.0);
                ui.checkbox(&mut permanent_now, "彻底删除（不经过回收站）");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                    let btn = egui::Button::new(
                        egui::RichText::new("确认删除").color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(0xc6, 0x28, 0x28));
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
    fn overview_tab(&mut self, ui: &mut egui::Ui) {
        let Some(res) = &self.result else {
            ui.label("暂无扫描结果。");
            return;
        };

        ui.horizontal_wrapped(|ui| {
            stat_card(ui, "总占用", &human_size(res.total_bytes));
            stat_card(ui, "文件", &res.total_files.to_string());
            stat_card(ui, "目录", &res.total_dirs.to_string());
            stat_card(ui, "清理候选", &res.plan.len().to_string());
            stat_card(
                ui,
                "候选合计",
                &human_size(res.plan.iter().map(|p| p.size).sum()),
            );
            if res.errors > 0 {
                stat_card(ui, "读取失败", &res.errors.to_string());
            }
            if res.skipped_reparse > 0 {
                stat_card(ui, "跳过链接", &res.skipped_reparse.to_string());
            }
        });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(format!("扫描根目录：{}", res.root.display()))
                .small()
                .weak(),
        );
        ui.add_space(4.0);
        ui.separator();

        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(4.0);
            ui.strong("按文件类型");
            egui::Grid::new("cats")
                .num_columns(3)
                .striped(true)
                .spacing([24.0, 4.0])
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("类型").weak());
                    ui.label(egui::RichText::new("文件数").weak());
                    ui.label(egui::RichText::new("占用").weak());
                    ui.end_row();
                    for (cat, n, b) in &res.categories {
                        ui.label(cat);
                        ui.label(n.to_string());
                        ui.label(human_size(*b));
                        ui.end_row();
                    }
                });

            ui.add_space(12.0);
            ui.strong(format!("占用最大的扩展名 Top {}", res.top_extensions.len()));
            egui::Grid::new("exts")
                .num_columns(3)
                .striped(true)
                .spacing([24.0, 4.0])
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("扩展名").weak());
                    ui.label(egui::RichText::new("文件数").weak());
                    ui.label(egui::RichText::new("占用").weak());
                    ui.end_row();
                    for (ext, n, b) in &res.top_extensions {
                        ui.label(ext);
                        ui.label(n.to_string());
                        ui.label(human_size(*b));
                        ui.end_row();
                    }
                });

            ui.add_space(12.0);
            ui.strong("占用最大的目录");
            ui.label(
                egui::RichText::new("已包含子目录的递归体积")
                    .small()
                    .weak(),
            );
            egui::Grid::new("dirs")
                .num_columns(2)
                .striped(true)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("占用").weak());
                    ui.label(egui::RichText::new("目录").weak());
                    ui.end_row();
                    for (p, b) in &res.largest_dirs {
                        ui.label(human_size(*b));
                        ui.label(p.display().to_string());
                        ui.end_row();
                    }
                });

            ui.add_space(12.0);
            ui.strong("最大的文件");
            egui::Grid::new("files")
                .num_columns(2)
                .striped(true)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("占用").weak());
                    ui.label(egui::RichText::new("文件").weak());
                    ui.end_row();
                    for (p, b) in &res.largest_files {
                        ui.label(human_size(*b));
                        ui.label(p.display().to_string());
                        ui.end_row();
                    }
                });
            ui.add_space(8.0);
        });
    }

    fn plan_tab(&mut self, ui: &mut egui::Ui) {
        let visible = self.visible_indices();
        let (sel_n, sel_b) = self.selection_stats();

        ui.horizontal_wrapped(|ui| {
            ui.label("风险：");
            ui.checkbox(&mut self.risk_filter[0], "低");
            ui.checkbox(&mut self.risk_filter[1], "中");
            ui.checkbox(&mut self.risk_filter[2], "高");
            ui.separator();
            ui.label("搜索：");
            ui.add_sized(
                [200.0, 20.0],
                egui::TextEdit::singleline(&mut self.search).hint_text("路径或依据关键字"),
            );
            ui.separator();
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
            ui.separator();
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
                let btn = egui::Button::new(
                    egui::RichText::new(format!("删除已选（{sel_n} 项，{}）", human_size(sel_b)))
                        .color(egui::Color32::WHITE),
                )
                .fill(if can_delete {
                    egui::Color32::from_rgb(0xc6, 0x28, 0x28)
                } else {
                    egui::Color32::from_gray(70)
                });
                if ui.add_enabled(can_delete, btn).clicked() {
                    self.confirm = Some(DeleteConfirm {
                        count: sel_n,
                        bytes: sel_b,
                        permanent: false,
                    });
                }
            });
        });

        ui.label(
            egui::RichText::new(format!(
                "共 {} 项候选，当前显示 {} 项。勾选即表示同意删除，默认送入回收站。",
                self.result.as_ref().map(|r| r.plan.len()).unwrap_or(0),
                visible.len()
            ))
            .small()
            .weak(),
        );
        ui.add_space(4.0);
        ui.separator();

        let Some(res) = &mut self.result else {
            return;
        };
        if res.plan.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label("没有发现候选项目。可以调低大文件阈值，或开启「N 天未修改」再扫一次。");
            });
            return;
        }

        use egui_extras::{Column, TableBuilder};
        let row_h = 22.0;
        // 表格宽度必须在这里（面板上下文）算好：滚动区/表格内部的
        // available_width() 会给出无穷大或带滚动条余量的值，直接用会撑出窗口。
        let avail = ui.available_width().max(720.0);
        let spacing = ui.spacing().item_spacing.x;
        let fixed_cols = 26.0 + 76.0 + 40.0 + 176.0 + 40.0 + 120.0;
        // 7 列之间有 6 个间隙，再给纵向滚动条留 14px。
        let gaps = spacing * 6.0 + 14.0;
        let path_w = (avail - fixed_cols - gaps).clamp(140.0, 900.0);
        let table_w = path_w + fixed_cols + gaps;
        // 用固定 id 的表格状态：窗口变窄时旧的列宽会被保留，需要每次重置，
        // 否则用户调整过一次列宽后布局就不再自适应。
        TableBuilder::new(ui)
            .id_salt(("plan_table", table_w as i32))
            .striped(true)
            .resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::exact(26.0))
            .column(Column::exact(76.0))
            .column(Column::exact(40.0))
            .column(Column::exact(path_w).clip(true))
            .column(Column::exact(176.0).clip(true))
            .column(Column::exact(40.0))
            .column(Column::exact(120.0))
            .header(24.0, |mut header| {
                for title in ["", "占用", "类型", "路径", "判断依据", "风险", "修改时间"] {
                    header.col(|ui| {
                        ui.strong(title);
                    });
                }
            })
            .body(|body| {
                body.rows(row_h, visible.len(), |mut row| {
                    let idx = visible[row.index()];
                    let item = &mut res.plan[idx];
                    row.col(|ui| {
                        ui.checkbox(&mut item.approved, "");
                    });
                    row.col(|ui| {
                        ui.label(human_size(item.size));
                    });
                    row.col(|ui| {
                        ui.label(item.kind.label());
                    });
                    row.col(|ui| {
                        let text = item.path.display().to_string();
                        ui.add(egui::Label::new(text).truncate())
                            .on_hover_text(item.path.display().to_string());
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(&item.reason).truncate())
                            .on_hover_text(&item.reason);
                    });
                    row.col(|ui| {
                        ui.colored_label(item.risk.color(), item.risk.label());
                    });
                    row.col(|ui| {
                        ui.label(egui::RichText::new(item.mtime_text()).small().weak());
                    });
                });
            });
    }
    fn result_tab(&mut self, ui: &mut egui::Ui) {
        let Some(outcome) = &self.outcome else {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| ui.label("还没有执行过删除。"));
            return;
        };

        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                egui::Color32::from_rgb(0x4c, 0xaf, 0x50),
                format!("成功 {} 项", outcome.deleted.len()),
            );
            ui.label(format!("释放 {}", human_size(outcome.freed)));
            if !outcome.failed.is_empty() {
                ui.colored_label(
                    egui::Color32::from_rgb(0xe5, 0x39, 0x35),
                    format!("失败 {} 项", outcome.failed.len()),
                );
            }
            if !outcome.skipped.is_empty() {
                ui.colored_label(
                    egui::Color32::from_rgb(0xfb, 0x8c, 0x00),
                    format!("跳过 {} 项", outcome.skipped.len()),
                );
            }
        });
        ui.add_space(6.0);

        egui::ScrollArea::vertical().show(ui, |ui| {
            if !outcome.skipped.is_empty() {
                ui.strong("跳过的项目");
                ui.label(
                    egui::RichText::new("被系统保护，或文件在扫描后被改动 / 已不存在。")
                        .small()
                        .weak(),
                );
                for (p, why) in &outcome.skipped {
                    ui.label(format!("• {}  ——  {}", p.display(), why));
                }
                ui.add_space(8.0);
            }
            if !outcome.failed.is_empty() {
                ui.strong("失败的项目");
                for (p, why) in &outcome.failed {
                    ui.colored_label(
                        egui::Color32::from_rgb(0xe5, 0x39, 0x35),
                        format!("• {}  ——  {}", p.display(), why),
                    );
                }
                ui.add_space(8.0);
            }
            ui.strong("已删除");
            for p in &outcome.deleted {
                ui.label(format!("• {}", p.display()));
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

fn stat_card(ui: &mut egui::Ui, title: &str, value: &str) {
    egui::Frame::group(ui.style())
        .inner_margin(egui::Margin::symmetric(12.0, 6.0))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(title).small().weak());
                ui.label(egui::RichText::new(value).size(18.0).strong());
            });
        });
}

/// 应用主题。egui 0.29 会优先跟随系统主题，必须显式设置 ThemePreference，
/// 否则系统是浅色时自定义的深色视觉会被覆盖。
fn apply_theme(ctx: &egui::Context, dark: bool) {
    ctx.set_theme(if dark {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });
    ctx.set_visuals(if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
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
