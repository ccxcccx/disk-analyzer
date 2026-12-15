//! 磁盘清理分析工具 —— 扫描、垃圾识别与重复检测核心逻辑。
//!
//! 纯数据模型 + 可中断扫描器：扫描线程通过 `Progress` 原子变量汇报进度，
//! 通过 `AtomicBool` 支持取消；界面层只轮询状态，不直接做文件系统操作。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MB: u64 = 1024 * 1024;

// ---------------------------------------------------------------------------
// 数据模型
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Risk {
    Low,
    Medium,
    High,
}

impl Risk {
    pub fn label(self) -> &'static str {
        match self {
            Risk::Low => "低",
            Risk::Medium => "中",
            Risk::High => "高",
        }
    }
    pub fn color(self) -> egui::Color32 {
        match self {
            Risk::Low => egui::Color32::from_rgb(0x4c, 0xaf, 0x50),
            Risk::Medium => egui::Color32::from_rgb(0xfb, 0x8c, 0x00),
            Risk::High => egui::Color32::from_rgb(0xe5, 0x39, 0x35),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::File => "文件",
            Kind::Dir => "目录",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlanItem {
    pub path: PathBuf,
    pub kind: Kind,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    pub category: String,
    pub reason: String,
    pub risk: Risk,
    pub approved: bool,
}

impl PlanItem {
    pub fn mtime_text(&self) -> String {
        self.mtime.map(format_time).unwrap_or_else(|| "-".into())
    }
}

#[derive(Debug, Default)]
pub struct ScanResult {
    pub root: PathBuf,
    pub total_files: u64,
    pub total_dirs: u64,
    pub total_bytes: u64,
    pub errors: u64,
    pub skipped_reparse: u64,
    pub duration: Duration,
    /// (扩展名, 文件数, 字节数)，按字节降序
    pub top_extensions: Vec<(String, u64, u64)>,
    /// (分类, 文件数, 字节数)，按字节降序
    pub categories: Vec<(String, u64, u64)>,
    /// (目录, 递归占用)，按字节降序
    pub largest_dirs: Vec<(PathBuf, u64)>,
    /// (文件, 字节)，按字节降序
    pub largest_files: Vec<(PathBuf, u64)>,
    pub plan: Vec<PlanItem>,
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub root: PathBuf,
    pub min_size: u64,
    pub older_than_days: Option<u64>,
    pub dupes: bool,
    pub min_dup_size: u64,
    pub top_n: usize,
    pub excludes: Vec<String>,
}

impl ScanOptions {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            min_size: 50 * MB,
            older_than_days: None,
            dupes: false,
            min_dup_size: MB,
            top_n: 20,
            excludes: Vec::new(),
        }
    }
}

/// 扫描进度，供界面线程轮询。
#[derive(Debug, Default)]
pub struct Progress {
    pub dirs: AtomicU64,
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub errors: AtomicU64,
    pub phase: Mutex<String>,
    pub dup_done: AtomicU64,
    pub dup_total: AtomicU64,
}

impl Progress {
    pub fn set_phase(&self, s: impl Into<String>) {
        if let Ok(mut g) = self.phase.lock() {
            *g = s.into();
        }
    }
    pub fn phase_text(&self) -> String {
        self.phase.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// 规则表
// ---------------------------------------------------------------------------

const SKIP_DIR_NAMES: &[&str] = &["$recycle.bin", "system volume information", "winsxs"];

const JUNK_DIR_NAMES: &[&str] = &[
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".cache",
    "cache",
    "caches",
    "temp",
    "tmp",
    ".tmp",
    "node_modules",
];

fn junk_file_reason(lower_name: &str) -> Option<&'static str> {
    match lower_name {
        "thumbs.db" | "ehthumbs.db" => return Some("系统缩略图缓存"),
        ".ds_store" => return Some("macOS 目录缓存"),
        _ => {}
    }
    if lower_name.starts_with("~$") {
        return Some("Office/WPS 临时文件");
    }
    let ext = Path::new(lower_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    Some(match ext {
        "tmp" => "临时文件 .tmp",
        "temp" => "临时文件 .temp",
        "bak" => "备份文件 .bak",
        "old" => "旧版本文件 .old",
        "crdownload" => "浏览器未完成下载",
        "part" => "未完成下载 .part",
        "download" => "未完成下载 .download",
        "!ut" => "未完成下载 .!ut",
        "dmp" => "崩溃转储文件 .dmp",
        _ => return None,
    })
}

pub fn category_of(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "rmvb" | "m4v" | "mpg"
        | "mpeg" | "3gp" | "vob" => "视频",
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "ape" | "opus" | "dsf" => "音频",
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "heic" | "raw"
        | "cr2" | "nef" | "psd" | "ai" | "svg" => "图片",
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "cab" | "zst" | "lz4" => "压缩包",
        "msi" | "msix" | "exe" | "iso" | "img" | "dmg" | "pkg" | "deb" | "rpm" | "apk"
        | "appx" => "安装包/镜像",
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pdf" | "txt" | "md" | "csv"
        | "rtf" | "odt" | "epub" | "mobi" => "文档",
        "py" | "js" | "ts" | "java" | "c" | "cpp" | "h" | "hpp" | "cs" | "go" | "rs" | "php"
        | "rb" | "html" | "css" | "json" | "xml" | "yml" | "yaml" | "sql" | "sh" | "bat"
        | "ps1" => "代码",
        "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" | "dbf" | "mdf" | "ldf" => "数据库",
        "vhd" | "vhdx" | "vmdk" | "qcow2" | "ova" => "虚拟磁盘",
        "ttf" | "otf" | "woff" | "woff2" | "fon" => "字体",
        "dll" | "so" | "dylib" | "lib" | "a" | "o" | "obj" | "pyc" | "pyd" | "class"
        | "jar" | "node" => "可执行/库",
        _ => "其他",
    }
}

// ---------------------------------------------------------------------------
// 路径与格式化
// ---------------------------------------------------------------------------

fn norm_path_str(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// 系统保护前缀（小写、反斜杠分隔）。
pub fn protected_prefixes() -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    #[cfg(windows)]
    {
        for k in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
            if let Ok(p) = std::env::var(k) {
                v.push(norm_path_str(&p));
            }
        }
        if let Ok(home) = std::env::var("USERPROFILE") {
            v.push(norm_path_str(&format!("{home}\\AppData\\Local\\Microsoft")));
            v.push(norm_path_str(&format!("{home}\\AppData\\Roaming\\Microsoft")));
            v.push(norm_path_str(&format!("{home}\\AppData\\Local\\Packages")));
        }
    }
    #[cfg(not(windows))]
    {
        for p in ["/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/sbin", "/sys", "/usr"] {
            v.push(p.to_string());
        }
    }
    v
}

pub fn is_protected(path: &Path, prefixes: &[String]) -> bool {
    let s = norm_path_str(&path.to_string_lossy());
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if matches!(
        name.as_str(),
        "pagefile.sys"
            | "hiberfil.sys"
            | "swapfile.sys"
            | "ntuser.dat"
            | "ntuser.ini"
            | "bootmgr"
            | "bootsect.bak"
            | "ntldr"
            | "boot.ini"
    ) {
        return true;
    }
    prefixes
        .iter()
        .any(|p| s == *p || s.starts_with(&format!("{p}\\")))
}

pub fn human_size(n: u64) -> String {
    let mut v = n as f64;
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{:.0} B", v)
    } else {
        format!("{:.2} {}", v, units[i])
    }
}

pub fn parse_size(text: &str) -> Option<u64> {
    let t: String = text
        .trim()
        .to_uppercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let n: f64 = num.parse().ok()?;
    if n < 0.0 {
        return None;
    }
    let mult: f64 = match unit.trim_end_matches('B').trim_end_matches('I') {
        "" => 1.0,
        "K" => 1024.0,
        "M" => 1024.0 * 1024.0,
        "G" => 1024.0 * 1024.0 * 1024.0,
        "T" => 1024.0_f64.powi(4),
        _ => return None,
    };
    Some((n * mult) as u64)
}

pub fn format_time(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_civil(secs)
}

pub fn format_civil(secs: i64) -> String {
    let s = secs + local_offset_secs();
    let days = s.div_euclid(86400);
    let tod = s.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        y,
        m,
        d,
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

#[cfg(windows)]
fn local_offset_secs() -> i64 {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
    unsafe {
        let mut local: SYSTEMTIME = std::mem::zeroed();
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut local);
        GetSystemTime(&mut utc);
        let to_secs = |t: &SYSTEMTIME| -> i64 {
            days_from_civil(t.wYear as i64, t.wMonth as i64, t.wDay as i64) * 86400
                + t.wHour as i64 * 3600
                + t.wMinute as i64 * 60
                + t.wSecond as i64
        };
        to_secs(&local) - to_secs(&utc)
    }
}

#[cfg(not(windows))]
fn local_offset_secs() -> i64 {
    // 非 Windows 上读取 TZ；无法确定时按 UTC 处理。
    let tz = std::env::var("TZ").unwrap_or_default();
    if let Some(idx) = tz.rfind(['+', '-']) {
        let sign = if tz.as_bytes()[idx] == b'-' { 1 } else { -1 };
        let digits: String = tz[idx + 1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(h) = digits.parse::<i64>() {
            return sign * h * 3600;
        }
    }
    0
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy as u64;
    era * 146097 + doe as i64 - 719468
}

/// 极简通配符匹配：`*`、`?`，两边都应已小写。
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    fn inner(p: &[u8], t: &[u8]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            b'*' => inner(&p[1..], t) || (!t.is_empty() && inner(p, &t[1..])),
            b'?' => !t.is_empty() && inner(&p[1..], &t[1..]),
            c => !t.is_empty() && t[0] == c && inner(&p[1..], &t[1..]),
        }
    }
    inner(pattern.as_bytes(), text.as_bytes())
}

// ---------------------------------------------------------------------------
// 扫描
// ---------------------------------------------------------------------------

pub fn scan(opts: &ScanOptions, progress: &Progress, cancel: &AtomicBool) -> Option<ScanResult> {
    let start = std::time::Instant::now();
    let root = opts.root.clone();
    let cutoff = opts
        .older_than_days
        .map(|d| SystemTime::now() - Duration::from_secs(d * 86400));
    let prefixes = protected_prefixes();
    let excludes: Vec<String> = opts.excludes.iter().map(|e| e.to_lowercase()).collect();
    progress.set_phase("扫描目录");

    let mut dir_direct: HashMap<PathBuf, u64> = HashMap::new();
    let mut junk_dir_roots: HashSet<PathBuf> = HashSet::new();
    let mut ext_stats: HashMap<String, (u64, u64)> = HashMap::new();
    let mut cat_stats: HashMap<&'static str, (u64, u64)> = HashMap::new();

    let mut large: Vec<(PathBuf, u64)> = Vec::new();
    let mut junk_files: Vec<(PathBuf, u64, Option<SystemTime>, &'static str)> = Vec::new();
    let mut old_files: Vec<(PathBuf, u64, Option<SystemTime>)> = Vec::new();
    let mut installers: Vec<(PathBuf, u64, Option<SystemTime>)> = Vec::new();
    let mut dup_cands: Vec<(PathBuf, u64, SystemTime)> = Vec::new();

    let mut total_files = 0u64;
    let mut total_dirs = 0u64;
    let mut total_bytes = 0u64;
    let mut errors = 0u64;
    let mut skipped_reparse = 0u64;

    let mut stack = vec![root.clone()];
    let mut last_report = std::time::Instant::now();

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        total_dirs += 1;
        let read = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => {
                errors += 1;
                dir_direct.insert(dir, 0);
                continue;
            }
        };
        let mut direct = 0u64;
        for entry in read.flatten() {
            let path = entry.path();
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };
            if meta.file_type().is_symlink() {
                skipped_reparse += 1;
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    skipped_reparse += 1;
                    continue;
                }
            }

            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_lowercase();
            if meta.is_dir() {
                if SKIP_DIR_NAMES.contains(&lower.as_str()) {
                    continue;
                }
                if !excludes.is_empty() && excludes.iter().any(|p| wildcard_match(p, &lower)) {
                    continue;
                }
                // 避免把扫描根目本身当成可删的缓存目录。
                if JUNK_DIR_NAMES.contains(&lower.as_str()) && path != root {
                    junk_dir_roots.insert(path.clone());
                }
                stack.push(path);
                continue;
            }

            let size = meta.len();
            let mtime = meta.modified().ok();
            direct += size;
            total_files += 1;
            total_bytes += size;

            let ext = Path::new(&lower)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{e}"))
                .unwrap_or_else(|| "(无扩展名)".to_string());
            let es = ext_stats.entry(ext.clone()).or_insert((0, 0));
            es.0 += 1;
            es.1 += size;
            let cat = category_of(&path);
            let cs = cat_stats.entry(cat).or_insert((0, 0));
            cs.0 += 1;
            cs.1 += size;

            if junk_dir_roots.iter().any(|r| path.starts_with(r)) {
                continue;
            }

            if let Some(reason) = junk_file_reason(&lower) {
                junk_files.push((path, size, mtime, reason));
                continue;
            }
            if matches!(
                ext.as_str(),
                ".msi" | ".msix" | ".iso" | ".img" | ".dmg" | ".pkg" | ".apk" | ".appx"
            ) || (ext == ".exe" && lower.contains("download"))
            {
                installers.push((path.clone(), size, mtime));
            }
            if size >= opts.min_size {
                large.push((path.clone(), size));
            }
            if let Some(c) = cutoff {
                if mtime.map(|m| m < c).unwrap_or(false) && size >= opts.min_size {
                    old_files.push((path.clone(), size, mtime));
                }
            }
            if opts.dupes && size >= opts.min_dup_size {
                if let Some(m) = mtime {
                    dup_cands.push((path, size, m));
                }
            }
        }
        dir_direct.insert(dir, direct);

        progress.dirs.store(total_dirs, Ordering::Relaxed);
        progress.files.store(total_files, Ordering::Relaxed);
        progress.bytes.store(total_bytes, Ordering::Relaxed);
        progress.errors.store(errors, Ordering::Relaxed);
        if last_report.elapsed() > Duration::from_millis(150) {
            last_report = std::time::Instant::now();
            progress.set_phase("扫描目录");
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    // 父目录汇总子目录占用（按深度从深到浅累加）。
    let mut dir_totals: HashMap<PathBuf, u64> = dir_direct.clone();
    let mut keys: Vec<PathBuf> = dir_totals.keys().cloned().collect();
    keys.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for d in keys {
        if d == root {
            continue;
        }
        if let (Some(&own), Some(parent)) = (dir_totals.get(&d), d.parent()) {
            if let Some(pv) = dir_totals.get_mut(parent) {
                *pv += own;
            }
        }
    }

    // 重复文件检测。
    let mut dup_groups: Vec<Vec<(PathBuf, u64, SystemTime)>> = Vec::new();
    if opts.dupes && !dup_cands.is_empty() {
        progress.set_phase("比对重复文件");
        dup_groups = find_duplicates(dup_cands, progress, cancel)?;
    }

    // 排行榜用快照，避免被后续计划构建消费。
    let mut largest_files = large.clone();
    largest_files.sort_by(|a, b| b.1.cmp(&a.1));
    largest_files.truncate(opts.top_n);

    // 组装计划。
    let mut plan: Vec<PlanItem> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();

    let add = |plan: &mut Vec<PlanItem>,
                   index: &mut HashMap<PathBuf, usize>,
                   path: PathBuf,
                   kind: Kind,
                   size: u64,
                   mtime: Option<SystemTime>,
                   category: String,
                   reason: String,
                   risk: Risk| {
        if is_protected(&path, &prefixes) {
            return;
        }
        if let Some(&i) = index.get(&path) {
            let it = &mut plan[i];
            if !it.reason.contains(&reason) {
                it.reason.push_str("; ");
                it.reason.push_str(&reason);
            }
            if risk > it.risk {
                it.risk = risk;
            }
            return;
        }
        index.insert(path.clone(), plan.len());
        plan.push(PlanItem {
            path,
            kind,
            size,
            mtime,
            category,
            reason,
            risk,
            approved: false,
        });
    };

    for d in &junk_dir_roots {
        let size = dir_totals.get(d).copied().unwrap_or(0);
        let mtime = fs::metadata(d).and_then(|m| m.modified()).ok();
        add(
            &mut plan,
            &mut index,
            d.clone(),
            Kind::Dir,
            size,
            mtime,
            "缓存目录".into(),
            "缓存/临时目录".into(),
            Risk::Medium,
        );
    }
    for (p, s, m, reason) in junk_files {
        add(&mut plan, &mut index, p, Kind::File, s, m, "临时文件".into(), reason.into(), Risk::Low);
    }
    for (p, s, m) in installers {
        let cat = category_of(&p).to_string();
        add(&mut plan, &mut index, p, Kind::File, s, m, cat, "安装包/镜像".into(), Risk::Medium);
    }
    for (p, s, m) in old_files {
        let days = m
            .and_then(|m| SystemTime::now().duration_since(m).ok())
            .map(|d| d.as_secs() / 86400)
            .unwrap_or(0);
        let cat = category_of(&p).to_string();
        add(
            &mut plan,
            &mut index,
            p,
            Kind::File,
            s,
            m,
            cat,
            format!("长期未修改（{days} 天）"),
            Risk::Medium,
        );
    }
    for (p, s) in large {
        let cat = category_of(&p).to_string();
        let m = fs::metadata(&p).and_then(|m| m.modified()).ok();
        add(&mut plan, &mut index, p, Kind::File, s, m, cat, "超大文件".into(), Risk::High);
    }
    for group in &dup_groups {
        let keep = &group[0];
        for (p, s, m) in &group[1..] {
            let cat = category_of(p).to_string();
            add(
                &mut plan,
                &mut index,
                p.clone(),
                Kind::File,
                *s,
                Some(*m),
                cat,
                format!("重复文件（保留 {}）", keep.0.display()),
                Risk::Medium,
            );
        }
    }

    plan.sort_by(|a, b| b.size.cmp(&a.size));

    let mut ext_vec: Vec<(String, u64, u64)> =
        ext_stats.into_iter().map(|(k, v)| (k, v.0, v.1)).collect();
    ext_vec.sort_by(|a, b| b.2.cmp(&a.2));
    ext_vec.truncate(opts.top_n);

    let mut cat_vec: Vec<(String, u64, u64)> = cat_stats
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.0, v.1))
        .collect();
    cat_vec.sort_by(|a, b| b.2.cmp(&a.2));

    let mut dir_vec: Vec<(PathBuf, u64)> =
        dir_totals.into_iter().filter(|(p, _)| p != &root).collect();
    dir_vec.sort_by(|a, b| b.1.cmp(&a.1));
    dir_vec.truncate(opts.top_n);

    Some(ScanResult {
        root,
        total_files,
        total_dirs,
        total_bytes,
        errors,
        skipped_reparse,
        duration: start.elapsed(),
        top_extensions: ext_vec,
        categories: cat_vec,
        largest_dirs: dir_vec,
        largest_files,
        plan,
    })
}

// ---------------------------------------------------------------------------
// 重复文件
// ---------------------------------------------------------------------------

fn find_duplicates(
    cands: Vec<(PathBuf, u64, SystemTime)>,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Option<Vec<Vec<(PathBuf, u64, SystemTime)>>> {
    use rayon::prelude::*;

    let mut by_size: HashMap<u64, Vec<(PathBuf, u64, SystemTime)>> = HashMap::new();
    for c in cands {
        by_size.entry(c.1).or_default().push(c);
    }
    let size_groups: Vec<Vec<(PathBuf, u64, SystemTime)>> = by_size
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(_, v)| v)
        .collect();
    progress
        .dup_total
        .store(size_groups.len() as u64, Ordering::Relaxed);
    progress.dup_done.store(0, Ordering::Relaxed);

    // 第一级：按大小分组的组内，用首 64KB 的内容哈希再分桶。
    let partial: Vec<Vec<(PathBuf, u64, SystemTime)>> = size_groups
        .into_par_iter()
        .map(|items| {
            if cancel.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let mut buckets: HashMap<u64, Vec<(PathBuf, u64, SystemTime)>> = HashMap::new();
            for it in items {
                if let Some(h) = hash_prefix(&it.0, 64 * 1024) {
                    buckets.entry(h).or_default().push(it);
                }
            }
            progress.dup_done.fetch_add(1, Ordering::Relaxed);
            buckets.into_values().filter(|v| v.len() > 1).collect::<Vec<_>>()
        })
        .reduce(Vec::new, |mut a, b| {
            a.extend(b);
            a
        });

    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    // 第二级：同桶内逐字节精确比对，避免哈希碰撞误判。
    let groups: Vec<Vec<(PathBuf, u64, SystemTime)>> = partial
        .into_par_iter()
        .map(|sub| {
            let mut out: Vec<Vec<(PathBuf, u64, SystemTime)>> = Vec::new();
            for it in sub {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let mut placed = false;
                for group in out.iter_mut() {
                    if same_content(&group[0].0, &it.0) {
                        group.push(it.clone());
                        placed = true;
                        break;
                    }
                }
                if !placed {
                    out.push(vec![it]);
                }
            }
            out.into_iter()
                .filter(|g| g.len() > 1)
                .map(|mut g| {
                    g.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
                    g
                })
                .collect::<Vec<_>>()
        })
        .reduce(Vec::new, |mut a, b| {
            a.extend(b);
            a
        });

    Some(groups)
}

/// 流式读取前 `limit` 字节的 FNV-1a 64 位哈希。
fn hash_prefix(path: &Path, limit: u64) -> Option<u64> {
    let f = fs::File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(1 << 16, f);
    let mut buf = vec![0u8; 1 << 16];
    let mut remaining = limit;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = reader.read(&mut buf[..want]).ok()?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x1000_0000_01b3);
        }
        remaining -= n as u64;
    }
    Some(hash)
}

/// 逐块比较两个文件内容是否完全一致。
fn same_content(a: &Path, b: &Path) -> bool {
    let (Ok(fa), Ok(fb)) = (fs::File::open(a), fs::File::open(b)) else {
        return false;
    };
    let mut ra = BufReader::with_capacity(1 << 20, fa);
    let mut rb = BufReader::with_capacity(1 << 20, fb);
    let mut ba = vec![0u8; 1 << 20];
    let mut bb = vec![0u8; 1 << 20];
    loop {
        let na = match ra.read(&mut ba) {
            Ok(n) => n,
            Err(_) => return false,
        };
        let nb = match rb.read(&mut bb) {
            Ok(n) => n,
            Err(_) => return false,
        };
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if na == 0 {
            return true;
        }
    }
}

// ---------------------------------------------------------------------------
// 删除
// ---------------------------------------------------------------------------

pub struct DeleteOutcome {
    pub deleted: Vec<PathBuf>,
    pub freed: u64,
    pub failed: Vec<(PathBuf, String)>,
    pub skipped: Vec<(PathBuf, String)>,
}

/// 按计划删除。`permanent=false` 时送入回收站（可还原）。
/// 执行前复核：系统保护路径、文件是否存在、大小是否与扫描时一致。
pub fn delete_items(
    items: &[PlanItem],
    permanent: bool,
    prefixes: &[String],
) -> DeleteOutcome {
    let mut out = DeleteOutcome {
        deleted: Vec::new(),
        freed: 0,
        failed: Vec::new(),
        skipped: Vec::new(),
    };
    for it in items {
        if is_protected(&it.path, prefixes) {
            out.skipped.push((it.path.clone(), "系统保护路径".into()));
            continue;
        }
        let meta = match fs::metadata(&it.path) {
            Ok(m) => m,
            Err(_) => {
                out.skipped.push((it.path.clone(), "已不存在".into()));
                continue;
            }
        };
        if it.kind == Kind::File && meta.len() != it.size {
            out.skipped.push((
                it.path.clone(),
                format!("大小已变化（{} → {}）", it.size, meta.len()),
            ));
            continue;
        }

        let result = if permanent {
            if it.kind == Kind::Dir {
                fs::remove_dir_all(&it.path)
            } else {
                fs::remove_file(&it.path)
            }
            .map_err(|e| e.to_string())
        } else {
            trash::delete(&it.path).map_err(|e| e.to_string())
        };

        match result {
            Ok(()) => {
                out.deleted.push(it.path.clone());
                out.freed += it.size;
            }
            Err(e) => out.failed.push((it.path.clone(), e)),
        }
    }
    out
}
