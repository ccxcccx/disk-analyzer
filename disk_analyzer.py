#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
disk_analyzer.py —— 磁盘文件分析 / 清理计划生成工具（Windows / Linux / macOS）

思路：先扫描、只生成“清理计划”，绝不直接删除；确认计划后再按清单安全删除。

用法：
  1) 扫描并生成报告（只读，不改动任何文件）
     python disk_analyzer.py scan "D:\\下载" --min-size 100MB --older-than 365 --dupes
     python disk_analyzer.py scan "D:\\" --min-size 500MB --dupes --top 30

  2) 打开输出目录里的 plan.csv，把确认要删的行的 delete 列从 no 改为 yes
  3) 先预演（默认就是试运行，不删除）：
     python disk_analyzer.py apply disk_report/plan.csv
  4) 真正删除（默认进回收站，可还原；--permanent 为彻底删除）：
     python disk_analyzer.py apply disk_report/plan.csv --yes
     python disk_analyzer.py apply disk_report/plan.csv --yes --permanent

输出文件（默认在 ./disk_report/）：
  plan.csv        清理计划（含风险等级，delete 列由你确认）
  summary.json    扫描摘要（体积分布、类型分布、最大目录/文件等）
  report.txt      控制台报告的文字版
  deleted_log.csv apply 删除日志

安全设计：
  * 默认只读扫描，删除必须显式 --yes；
  * Windows 下默认送入回收站，可还原；彻底删除需额外 --permanent；
  * 系统关键目录/文件（Windows、Program Files、pagefile.sys 等）永不列入计划；
  * 删除前会复核文件大小是否与扫描时一致，变化则跳过；
  * 支持长路径、跳过符号链接/目录联接（junction）避免死循环。

作者：Claude Code   版本：1.0
"""

from __future__ import annotations

import argparse
import csv
import fnmatch
import hashlib
import json
import os
import re
import shutil
import sys
import time
import unicodedata
from collections import defaultdict
from datetime import datetime

VERSION = "1.0"
IS_WIN = os.name == "nt"
FILE_ATTRIBUTE_REPARSE_POINT = 0x400
MB = 1024 * 1024

# ---------------------------------------------------------------------------
# 常量：文件分类、垃圾特征、默认跳过、系统保护
# ---------------------------------------------------------------------------

EXT_CATEGORY = {}


def _reg(category, exts):
    for e in exts:
        EXT_CATEGORY[e] = category


_reg("视频", [".mp4", ".mkv", ".avi", ".mov", ".wmv", ".flv", ".webm", ".rmvb", ".m4v", ".ts", ".mpg", ".mpeg", ".3gp", ".vob"])
_reg("音频", [".mp3", ".flac", ".wav", ".aac", ".ogg", ".m4a", ".wma", ".ape", ".opus", ".dsf"])
_reg("图片", [".jpg", ".jpeg", ".png", ".gif", ".bmp", ".webp", ".tif", ".tiff", ".heic", ".raw", ".cr2", ".nef", ".psd", ".ai", ".svg"])
_reg("压缩包", [".zip", ".rar", ".7z", ".tar", ".gz", ".bz2", ".xz", ".cab", ".zst", ".lz4"])
_reg("安装包/镜像", [".msi", ".msix", ".exe", ".iso", ".img", ".dmg", ".pkg", ".deb", ".rpm", ".apk", ".appx"])
_reg("文档", [".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".pdf", ".txt", ".md", ".csv", ".rtf", ".odt", ".epub", ".mobi"])
_reg("代码", [".py", ".js", ".ts", ".java", ".c", ".cpp", ".h", ".hpp", ".cs", ".go", ".rs", ".php", ".rb", ".html", ".css", ".json", ".xml", ".yml", ".yaml", ".sql", ".sh", ".bat", ".ps1"])
_reg("数据库", [".db", ".sqlite", ".sqlite3", ".mdb", ".accdb", ".dbf", ".mdf", ".ldf"])
_reg("虚拟磁盘", [".vhd", ".vhdx", ".vmdk", ".qcow2", ".ova"])
_reg("字体", [".ttf", ".otf", ".woff", ".woff2", ".fon"])
_reg("可执行/库", [".dll", ".so", ".dylib", ".lib", ".a", ".o", ".obj", ".pyc", ".pyd", ".class", ".jar", ".node"])

# 文件名命中即视为“临时/垃圾”文件（不区分大小写）
JUNK_FILE_PATTERNS = [
    (r"^thumbs\.db$", "系统缩略图缓存"),
    (r"^\.ds_store$", "macOS 目录缓存"),
    (r"^ehthumbs\.db$", "系统缩略图缓存"),
    (r"^~\$.*", "Office/WPS 临时文件"),
    (r".*\.tmp$", "临时文件 .tmp"),
    (r".*\.temp$", "临时文件 .temp"),
    (r".*\.bak$", "备份文件 .bak"),
    (r".*\.old$", "旧版本文件 .old"),
    (r".*\.crdownload$", "浏览器未完成下载"),
    (r".*\.part$", "未完成下载 .part"),
    (r".*\.download$", "未完成下载 .download"),
    (r".*\.!ut$", "未完成下载 .!ut"),
    (r".*\.dmp$", "崩溃转储文件 .dmp"),
]

# 目录名命中即视为“缓存/临时目录”（整目录给出计划）
JUNK_DIR_NAMES = {
    "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".tox",
    ".cache", "cache", "caches", "temp", "tmp", ".tmp",
    "node_modules", ".gradle", ".m2", "deriveddata",
}

# 默认完全跳过的目录（不扫描、不计入）
SKIP_DIR_NAMES = {
    "$recycle.bin", "system volume information", "winsxs",
}

# 系统关键路径，永不列入清理计划
PROTECTED_PREFIXES = []
PROTECTED_NAMES = {
    "pagefile.sys", "hiberfil.sys", "swapfile.sys", "ntuser.dat",
    "ntuser.ini", "bootmgr", "bootsect.bak", "ntldr", "boot.ini",
}

RISK_ORDER = {"低": 0, "中": 1, "高": 2}


def build_protected_prefixes():
    prefixes = []
    if IS_WIN:
        for key in ("SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"):
            v = os.environ.get(key)
            if v:
                prefixes.append(v)
    else:
        prefixes += ["/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc",
                     "/sbin", "/sys", "/usr", "/var/lib"]
    home = os.path.expanduser("~")
    if home:
        # 只保护用户目录下的系统级子目录，其余照常分析
        for sub in ("AppData/Local/Microsoft", "AppData/Roaming/Microsoft",
                    "AppData/Local/Packages"):
            prefixes.append(os.path.join(home, sub))
    return [norm_path(p) for p in prefixes]


# ---------------------------------------------------------------------------
# 通用工具函数
# ---------------------------------------------------------------------------

def norm_path(p):
    """统一为可比对的绝对路径（Windows 转小写、去掉 \\\\?\\ 前缀）。"""
    p = os.path.abspath(p)
    if IS_WIN:
        p = p.replace("/", "\\")
        if p.startswith("\\\\?\\UNC\\"):
            p = "\\\\" + p[8:]
        elif p.startswith("\\\\?\\"):
            p = p[4:]
        p = p.lower()
    return p


def long_path(p):
    """Windows 长路径前缀，避免 260 字符限制。"""
    if not IS_WIN or not p:
        return p
    if p.startswith("\\\\?\\"):
        return p
    if len(p) >= 240:
        p = os.path.abspath(p)
        if p.startswith("\\\\"):
            return "\\\\?\\UNC\\" + p[2:]
        return "\\\\?\\" + p
    return p


def display_path(p):
    """去掉长路径前缀，仅用于展示/写报告。"""
    if not p:
        return p
    if p.startswith("\\\\?\\UNC\\"):
        return "\\\\" + p[8:]
    if p.startswith("\\\\?\\"):
        return p[4:]
    return p


def human_size(n):
    n = float(n)
    for unit in ("B", "KB", "MB", "GB", "TB", "PB"):
        if n < 1024 or unit == "PB":
            if unit == "B":
                return "%d B" % n
            return "%.2f %s" % (n, unit)
        n /= 1024.0


def parse_size(s):
    t = str(s).strip().upper().replace(" ", "")
    m = re.fullmatch(r"([0-9]*\.?[0-9]+)([KMGT]?)(I?B?)", t)
    if not m:
        raise argparse.ArgumentTypeError("无法识别的大小: %r（示例：1024、50MB、2G）" % s)
    num = float(m.group(1))
    unit = m.group(2)
    mult = {"": 1, "K": 1024, "M": MB, "G": 1024 ** 3, "T": 1024 ** 4}[unit]
    return int(num * mult)


def is_protected(path):
    n = norm_path(path)
    if os.path.basename(n) in PROTECTED_NAMES:
        return True
    for pre in PROTECTED_PREFIXES:
        if n == pre or n.startswith(pre + os.sep):
            return True
    return False


def _width(s):
    return sum(2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1 for ch in str(s))


def _cut(s, max_width, keep_tail=False):
    s = str(s)
    if _width(s) <= max_width:
        return s
    chars = list(s)
    if keep_tail:
        chars.reverse()
    out, w = "", 0
    for ch in chars:
        cw = 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1
        if w + cw > max_width - 1:
            break
        out += ch
        w += cw
    if keep_tail:
        return "…" + out[::-1]
    return out + "…"


def print_table(headers, rows, max_widths=None, aligns=None, tails=None, out=sys.stdout):
    rows = [[_cut(c, max_widths[i], bool(tails and tails[i])) if max_widths else str(c)
             for i, c in enumerate(r)] for r in rows]
    widths = [_width(h) for h in headers]
    for r in rows:
        for i, c in enumerate(r):
            widths[i] = max(widths[i], _width(c))
    aligns = aligns or ["<"] * len(headers)

    def line(cells):
        parts = []
        for i, c in enumerate(cells):
            pad = widths[i] - _width(c)
            if aligns[i] == "r":
                parts.append(" " * pad + c)
            else:
                parts.append(c + " " * pad)
        return "  ".join(parts)

    out.write(line(headers) + "\n")
    out.write("  ".join("-" * w for w in widths) + "\n")
    for r in rows:
        out.write(line(r) + "\n")


class Tee:
    """同时写到控制台和 report.txt。"""

    def __init__(self, path):
        self.f = open(path, "w", encoding="utf-8")

    def write(self, s):
        sys.stdout.write(s)
        self.f.write(s)

    def flush(self):
        sys.stdout.flush()
        self.f.flush()

    def close(self):
        self.f.close()


# ---------------------------------------------------------------------------
# 扫描
# ---------------------------------------------------------------------------

class ScanOptions:
    def __init__(self, root, min_size, older_days, dupes, min_dup_size, top, excludes):
        self.root = root
        self.min_size = min_size
        self.older_days = older_days
        self.dupes = dupes
        self.min_dup_size = min_dup_size
        self.top = top
        self.excludes = excludes


def matches_exclude(name, path, patterns):
    low_name = name.lower()
    low_path = path.lower()
    for pat in patterns:
        p = pat.lower()
        if fnmatch.fnmatch(low_name, p) or fnmatch.fnmatch(low_path, p):
            return True
    return False


def is_reparse(st):
    return bool(getattr(st, "st_file_attributes", 0) & FILE_ATTRIBUTE_REPARSE_POINT)


def scan(opts):
    root = long_path(os.path.abspath(opts.root))
    cutoff = time.time() - opts.older_days * 86400 if opts.older_days else None

    dir_direct = {}
    junk_dir_roots = []
    large, junk_files, old_files, installers, dup_cands = [], [], [], [], []
    ext_stats = defaultdict(lambda: [0, 0])

    total_files = total_size = 0
    dir_count = 0
    errors = 0
    err_samples = []
    skipped = {"dirs": 0, "reparse": 0}

    stack = [root]
    last_report = time.time()
    pattern_cache = [(re.compile(p, re.IGNORECASE), reason) for p, reason in JUNK_FILE_PATTERNS]

    while stack:
        d = stack.pop()
        dir_count += 1
        direct = 0
        try:
            with os.scandir(d) as it:
                entries = list(it)
        except OSError as e:
            errors += 1
            dir_direct[d] = 0
            if len(err_samples) < 5:
                err_samples.append((display_path(d), str(e)))
            continue

        for e in entries:
            try:
                st = e.stat(follow_symlinks=False)
            except OSError:
                errors += 1
                continue
            if is_reparse(st):
                skipped["reparse"] += 1
                continue

            if stat_is_dir(e, st):
                base = e.name.lower()
                if base in SKIP_DIR_NAMES:
                    skipped["dirs"] += 1
                    continue
                if opts.excludes and matches_exclude(e.name, e.path, opts.excludes):
                    skipped["dirs"] += 1
                    continue
                if base in JUNK_DIR_NAMES and os.path.normcase(e.path) != os.path.normcase(root) \
                        and not _under_any(e.path, junk_dir_roots):
                    junk_dir_roots.append(e.path)
                stack.append(e.path)
                continue

            size = st.st_size
            mtime = st.st_mtime
            direct += size
            total_files += 1
            total_size += size

            name = e.name
            lower = name.lower()
            ext = os.path.splitext(lower)[1]
            bucket = ext_stats[ext]
            bucket[0] += 1
            bucket[1] += size

            # 位于垃圾目录内的文件不再单独列出
            if _under_any(e.path, junk_dir_roots):
                continue

            rec = {"path": e.path, "size": size, "mtime": mtime}
            reason = None
            for rx, rr in pattern_cache:
                if rx.match(lower):
                    reason = rr
                    break
            if reason:
                junk_files.append(dict(rec, reason=reason))
                continue

            if ext in (".msi", ".msix", ".iso", ".img", ".dmg", ".pkg", ".apk", ".appx") or (
                ext == ".exe" and "download" in lower
            ):
                installers.append(dict(rec, reason="安装包/镜像"))
            if size >= opts.min_size:
                large.append(dict(rec))
            if cutoff and mtime < cutoff and size >= opts.min_size:
                old_files.append(dict(rec))
            if opts.dupes and size >= opts.min_dup_size:
                dup_cands.append(dict(rec))

        dir_direct[d] = direct

        if time.time() - last_report > 2:
            sys.stderr.write("\r扫描中... 目录 %d，文件 %d，已统计 %s   " % (
                dir_count, total_files, human_size(total_size)))
            sys.stderr.flush()
            last_report = time.time()

    if total_files:
        sys.stderr.write("\r" + " " * 70 + "\r")
        sys.stderr.flush()

    dir_totals = _compute_dir_totals(dir_direct)
    return {
        "root": root,
        "files": total_files,
        "dirs": dir_count,
        "size": total_size,
        "errors": errors,
        "err_samples": err_samples,
        "skipped": skipped,
        "dir_totals": dir_totals,
        "ext_stats": dict(ext_stats),
        "large": large,
        "old": old_files,
        "junk_files": junk_files,
        "junk_dirs": [{"path": p, "size": dir_totals.get(p, 0), "mtime": _safe_mtime(p)}
                      for p in junk_dir_roots],
        "installers": installers,
        "dup_cands": dup_cands,
    }


def stat_is_dir(entry, st):
    """判断目录，且不跟随 junction / symlink。"""
    try:
        return entry.is_dir(follow_symlinks=False)
    except OSError:
        return False


def _safe_mtime(p):
    try:
        return os.stat(long_path(p)).st_mtime
    except OSError:
        return 0.0


def _under_any(path, roots):
    if not roots:
        return False
    return any(path == r or path.startswith(r + os.sep) for r in roots)


def _compute_dir_totals(dir_direct):
    totals = dict(dir_direct)
    # 目录深度优先累加，父目录汇总所有子目录
    for d in sorted(totals.keys(), key=lambda x: x.count(os.sep), reverse=True):
        parent = os.path.dirname(d)
        if parent and parent in totals:
            totals[parent] += totals[d]
    return totals


# ---------------------------------------------------------------------------
# 重复文件
# ---------------------------------------------------------------------------

def _hash_file(path, limit=None, chunk=1 << 20):
    h = hashlib.blake2b(digest_size=16)
    with open(long_path(path), "rb") as f:
        remaining = limit
        while True:
            n = chunk if remaining is None else min(chunk, remaining)
            if n <= 0:
                break
            b = f.read(n)
            if not b:
                break
            h.update(b)
            if remaining is not None:
                remaining -= len(b)
    return h.hexdigest()


def find_duplicates(cands):
    """按 大小 -> 首 64KB 哈希 -> 全文件哈希 三级比对，返回重复组列表。"""
    groups = []
    by_size = defaultdict(list)
    for r in cands:
        by_size[r["size"]].append(r)

    size_groups = [v for v in by_size.values() if len(v) > 1]
    total = len(size_groups)
    done = 0
    for items in size_groups:
        done += 1
        if total > 20 and done % 20 == 0:
            sys.stderr.write("\r重复文件比对... %d/%d 组   " % (done, total))
            sys.stderr.flush()
        by_partial = defaultdict(list)
        for rec in items:
            try:
                by_partial[_hash_file(rec["path"], limit=65536)].append(rec)
            except OSError:
                continue
        for sub in by_partial.values():
            if len(sub) < 2:
                continue
            by_full = defaultdict(list)
            for rec in sub:
                try:
                    by_full[_hash_file(rec["path"])].append(rec)
                except OSError:
                    continue
            for same in by_full.values():
                if len(same) > 1:
                    same.sort(key=lambda r: (r["mtime"], len(r["path"])))
                    groups.append(same)
    if total > 20:
        sys.stderr.write("\r" + " " * 70 + "\r")
        sys.stderr.flush()
    return groups


# ---------------------------------------------------------------------------
# 生成清理计划
# ---------------------------------------------------------------------------

def build_plan(data):
    plan = {}
    order = {k: i for i, k in enumerate(sorted(RISK_ORDER, key=RISK_ORDER.get))}

    def add(path, kind, size, mtime, reason, risk, category="其他"):
        if is_protected(path):
            return
        row = plan.get(path)
        if row:
            if reason not in row["reason"]:
                row["reason"] += "; " + reason
            if order[risk] > order[row["risk"]]:  # type: ignore[index]
                row["risk"] = risk
        else:
            plan[path] = {
                "path": path, "kind": kind, "size": size, "mtime": mtime,
                "category": category, "reason": reason, "risk": risk,
            }

    for rec in data["junk_dirs"]:
        add(rec["path"], "dir", rec["size"], rec["mtime"], "缓存/临时目录", "中", "缓存目录")
    for rec in data["junk_files"]:
        add(rec["path"], "file", rec["size"], rec["mtime"], rec["reason"], "低", "临时文件")
    for rec in data["installers"]:
        add(rec["path"], "file", rec["size"], rec["mtime"], "安装包/镜像", "中", "安装包/镜像")
    for rec in data["old"]:
        days = int((time.time() - rec["mtime"]) / 86400)
        add(rec["path"], "file", rec["size"], rec["mtime"],
            "长期未修改（%d 天）" % days, "中", ext_category(rec["path"]))
    for rec in data["large"]:
        add(rec["path"], "file", rec["size"], rec["mtime"], "超大文件", "高", ext_category(rec["path"]))

    if data.get("dup_groups"):
        for group in data["dup_groups"]:
            keep = group[0]
            for rec in group[1:]:
                add(rec["path"], "file", rec["size"], rec["mtime"],
                    "重复文件（保留 %s）" % display_path(keep["path"]), "中", ext_category(rec["path"]))

    rows = sorted(plan.values(), key=lambda r: r["size"], reverse=True)
    return rows


def ext_category(path):
    return EXT_CATEGORY.get(os.path.splitext(path.lower())[1], "其他")


# ---------------------------------------------------------------------------
# 输出报告
# ---------------------------------------------------------------------------

def write_plan_csv(path, rows):
    with open(path, "w", encoding="utf-8-sig", newline="") as f:
        w = csv.writer(f)
        w.writerow(["path", "kind", "size", "size_h", "mtime", "category",
                    "reason", "risk", "delete"])
        for r in rows:
            w.writerow([
                display_path(r["path"]), r["kind"], r["size"], human_size(r["size"]),
                datetime.fromtimestamp(r["mtime"]).strftime("%Y-%m-%d %H:%M:%S") if r["mtime"] else "",
                r["category"], r["reason"], r["risk"], "no",
            ])


def write_summary_json(path, summary):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(summary, f, ensure_ascii=False, indent=2)


def build_summary(opts, data, plan, duration):
    by_reason = defaultdict(lambda: [0, 0])
    for r in plan:
        key = r["reason"].split("（")[0]
        by_reason[key][0] += 1
        by_reason[key][1] += r["size"]

    cat_stats = defaultdict(lambda: [0, 0])
    for ext, (cnt, sz) in data["ext_stats"].items():
        cat = EXT_CATEGORY.get(ext, "其他")
        cat_stats[cat][0] += cnt
        cat_stats[cat][1] += sz

    top_ext = sorted(data["ext_stats"].items(), key=lambda kv: kv[1][1], reverse=True)[:20]
    top_dirs = sorted(((p, s) for p, s in data["dir_totals"].items() if p != data["root"]),
                      key=lambda kv: kv[1], reverse=True)[:opts.top]
    top_files = sorted(data["large"], key=lambda r: r["size"], reverse=True)[:opts.top]

    return {
        "version": VERSION,
        "scanned_at": datetime.now().strftime("%Y-%m-%d %H:%M:%S"),
        "root": display_path(data["root"]),
        "duration_sec": round(duration, 1),
        "totals": {
            "files": data["files"],
            "dirs": data["dirs"],
            "bytes": data["size"],
            "human": human_size(data["size"]),
            "errors": data["errors"],
            "skipped_dirs": data["skipped"]["dirs"],
            "skipped_reparse": data["skipped"]["reparse"],
        },
        "categories": [
            {"category": c, "files": v[0], "bytes": v[1], "human": human_size(v[1])}
            for c, v in sorted(cat_stats.items(), key=lambda kv: kv[1][1], reverse=True)
        ],
        "top_extensions": [
            {"ext": k or "(无扩展名)", "files": v[0], "bytes": v[1], "human": human_size(v[1])}
            for k, v in top_ext
        ],
        "largest_dirs": [
            {"path": display_path(p), "bytes": s, "human": human_size(s)} for p, s in top_dirs
        ],
        "largest_files": [
            {"path": display_path(r["path"]), "bytes": r["size"], "human": human_size(r["size"])}
            for r in top_files
        ],
        "plan_summary": [
            {"reason": k, "count": v[0], "bytes": v[1], "human": human_size(v[1])}
            for k, v in sorted(by_reason.items(), key=lambda kv: kv[1][1], reverse=True)
        ],
        "plan_total": {
            "count": len(plan),
            "bytes": sum(r["size"] for r in plan),
            "human": human_size(sum(r["size"] for r in plan)),
        },
        "error_samples": [{"path": p, "error": e} for p, e in data["err_samples"]],
    }


def print_report(opts, data, plan, summary, out_dir, out):
    w = out.write
    w("\n" + "=" * 78 + "\n")
    w("  磁盘分析报告   %s\n" % summary["scanned_at"])
    w("  扫描路径：%s\n" % summary["root"])
    w("  耗时 %.1f 秒，共 %d 个文件 / %d 个目录，总计 %s\n" % (
        summary["duration_sec"], data["files"], data["dirs"], human_size(data["size"])))
    if data["errors"]:
        w("  ⚠ 有 %d 处目录无法读取（权限或占用），已跳过。\n" % data["errors"])
    w("=" * 78 + "\n")

    # 1. 类型分布
    w("\n【按文件类型分布】\n")
    rows = [(c["category"], str(c["files"]), c["human"]) for c in summary["categories"][:12] if c["bytes"] > 0]
    if rows:
        print_table(["类型", "文件数", "占用"], rows, max_widths=[16, 12, 12],
                    aligns=["<", "r", "r"], out=out)

    # 2. 扩展名 Top
    w("\n【占用最大的扩展名 Top %d】\n" % min(15, len(summary["top_extensions"])))
    rows = [(e["ext"], str(e["files"]), e["human"]) for e in summary["top_extensions"][:15]]
    if rows:
        print_table(["扩展名", "文件数", "占用"], rows, max_widths=[16, 12, 12],
                    aligns=["<", "r", "r"], out=out)

    # 3. 最大目录
    w("\n【占用最大的目录 Top %d】\n" % opts.top)
    rows = [(human_size(s), display_path(p)) for p, s in
            sorted(((p, s) for p, s in data["dir_totals"].items() if p != data["root"]),
                   key=lambda kv: kv[1], reverse=True)[:opts.top]]
    if rows:
        print_table(["占用", "目录"], rows, max_widths=[12, 100], aligns=["r", "<"],
                    tails=[False, True], out=out)

    # 4. 最大文件
    w("\n【最大的文件 Top %d】\n" % opts.top)
    rows = [(human_size(r["size"]), display_path(r["path"])) for r in
            sorted(data["large"], key=lambda x: x["size"], reverse=True)[:opts.top]]
    if rows:
        print_table(["占用", "文件"], rows, max_widths=[12, 100], aligns=["r", "<"],
                    tails=[False, True], out=out)
    else:
        w("（没有达到 --min-size 阈值的文件）\n")

    # 5. 清理候选汇总
    w("\n【清理候选汇总】\n")
    rows = [(c["reason"], str(c["count"]), c["human"]) for c in summary["plan_summary"]]
    if rows:
        print_table(["类别", "数量", "可释放"], rows, max_widths=[30, 10, 12],
                    aligns=["<", "r", "r"], out=out)
        w("\n  合计 %d 项，理论可释放约 %s\n" % (
            summary["plan_total"]["count"], summary["plan_total"]["human"]))
    else:
        w("（未发现可清理项，试试调低 --min-size 或加上 --older-than）\n")

    w("\n【输出文件】\n")
    w("  清理计划：%s\n" % os.path.join(out_dir, "plan.csv"))
    w("  扫描摘要：%s\n" % os.path.join(out_dir, "summary.json"))
    w("  文字报告：%s\n" % os.path.join(out_dir, "report.txt"))
    w("\n  下一步：在 plan.csv 中把要删的行 delete 列改为 yes，然后执行：\n")
    w("    python disk_analyzer.py apply \"%s\"            # 预演，不删除\n" %
      os.path.join(out_dir, "plan.csv"))
    w("    python disk_analyzer.py apply \"%s\" --yes      # 送回收站\n" %
      os.path.join(out_dir, "plan.csv"))
    w("=" * 78 + "\n")


# ---------------------------------------------------------------------------
# scan 子命令
# ---------------------------------------------------------------------------

def cmd_scan(args):
    root = os.path.abspath(args.root)
    if not os.path.exists(root):
        sys.exit("路径不存在：%s" % root)
    if not os.path.isdir(root):
        sys.exit("不是目录：%s" % root)

    excludes = []
    for item in args.exclude:
        excludes += [x.strip() for x in item.split(",") if x.strip()]

    opts = ScanOptions(root, args.min_size, args.older_than, args.dupes,
                       args.min_dup_size, args.top, excludes)

    out_dir = os.path.abspath(args.out)
    os.makedirs(out_dir, exist_ok=True)

    t0 = time.time()
    data = scan(opts)
    if args.dupes:
        data["dup_groups"] = find_duplicates(data["dup_cands"])
        del data["dup_cands"]
    else:
        data["dup_groups"] = []
    duration = time.time() - t0

    plan = build_plan(data)
    summary = build_summary(opts, data, plan, duration)

    write_plan_csv(os.path.join(out_dir, "plan.csv"), plan)
    write_summary_json(os.path.join(out_dir, "summary.json"), summary)

    tee = Tee(os.path.join(out_dir, "report.txt"))
    try:
        print_report(opts, data, plan, summary, out_dir, tee)
    finally:
        tee.close()


# ---------------------------------------------------------------------------
# apply 子命令：按计划删除
# ---------------------------------------------------------------------------

def _recycle_windows(paths):
    """调用 Shell API 将文件/目录送入回收站，返回失败列表。"""
    import ctypes
    from ctypes import wintypes

    class SHFILEOPSTRUCTW(ctypes.Structure):
        _fields_ = [
            ("hwnd", wintypes.HWND),
            ("wFunc", wintypes.UINT),
            ("pFrom", wintypes.LPCWSTR),
            ("pTo", wintypes.LPCWSTR),
            ("fFlags", wintypes.WORD),
            ("fAnyOperationsAborted", wintypes.BOOL),
            ("hNameMappings", ctypes.c_void_p),
            ("lpszProgressTitle", wintypes.LPCWSTR),
        ]

    FO_DELETE = 3
    flags = 0x0004 | 0x0010 | 0x0040 | 0x0400  # SILENT | NOCONFIRMATION | ALLOWUNDO | NOERRORUI
    failed = []
    shell32 = ctypes.windll.shell32
    for i in range(0, len(paths), 50):
        batch = paths[i:i + 50]
        p_from = "\0".join(batch) + "\0\0"
        op = SHFILEOPSTRUCTW()
        op.hwnd = None
        op.wFunc = FO_DELETE
        op.pFrom = p_from
        op.pTo = None
        op.fFlags = flags
        rc = shell32.SHFileOperationW(ctypes.byref(op))
        if rc != 0 or op.fAnyOperationsAborted:
            failed.extend(batch)
    return failed


def _permanent_delete(path):
    if os.path.isdir(path) and not os.path.islink(path):
        shutil.rmtree(long_path(path), onerror=_rmtree_onerror)
    else:
        os.remove(long_path(path))


def _rmtree_onerror(func, p, exc_info):
    try:
        os.chmod(p, 0o700)
        func(p)
    except OSError:
        raise


def cmd_apply(args):
    plan_path = os.path.abspath(args.plan)
    if not os.path.exists(plan_path):
        sys.exit("计划文件不存在：%s" % plan_path)

    with open(plan_path, "r", encoding="utf-8-sig", newline="") as f:
        reader = csv.DictReader(f)
        if not reader.fieldnames or "path" not in reader.fieldnames:
            sys.exit("plan.csv 格式不正确，缺少 path 列")
        rows = list(reader)

    selected = []
    for r in rows:
        flag = (r.get("delete") or "").strip().lower()
        if flag not in ("yes", "y", "1", "true", "是", "√"):
            continue
        p = (r.get("path") or "").strip()
        if not p:
            continue
        selected.append(r)

    if not selected:
        print("plan.csv 中没有任何 delete=yes 的行。")
        print("请先用 Excel/文本编辑器打开 %s，把确认删除的行 delete 列改为 yes。" % plan_path)
        return

    safe, refused = [], []
    for r in selected:
        p = os.path.abspath(r["path"])
        if is_protected(p):
            refused.append((p, "系统保护路径"))
            continue
        if not os.path.exists(long_path(p)):
            refused.append((p, "已不存在"))
            continue
        kind = (r.get("kind") or "file").strip().lower()
        if kind != "dir":
            try:
                expect = int(float(r.get("size") or 0))
                real = os.stat(long_path(p)).st_size
            except (OSError, ValueError) as e:
                refused.append((p, "无法读取：%s" % e))
                continue
            if expect and real != expect:
                refused.append((p, "大小已变化（%d → %d），跳过" % (expect, real)))
                continue
        safe.append((p, kind, int(float(r.get("size") or 0)), r.get("reason", "")))

    total_bytes = sum(x[2] for x in safe)
    print("\n计划中标记删除：%d 项（可释放 %s）" % (len(safe), human_size(total_bytes)))
    if refused:
        print("按安全检查跳过：%d 项" % len(refused))
        for p, why in refused[:10]:
            print("  - %s  [%s]" % (display_path(p), why))
        if len(refused) > 10:
            print("  ... 其余 %d 项略" % (len(refused) - 10))

    mode = "彻底删除" if args.permanent else "移到回收站"
    if not args.yes:
        print("\n当前为预演模式，不会删除任何文件。将要执行：%s\n" % mode)
        for p, kind, size, reason in safe[:50]:
            print("  [%s] %10s  %s  (%s)" % (kind, human_size(size), display_path(p), reason))
        if len(safe) > 50:
            print("  ... 其余 %d 项略" % (len(safe) - 50))
        print("\n确认无误后加 --yes 真正执行：")
        print("  python disk_analyzer.py apply \"%s\" --yes%s" % (
            plan_path, " --permanent" if args.permanent else ""))
        return

    if IS_WIN:
        print("\n正在删除（%s）..." % mode)
        if args.permanent:
            failed = []
            for p, _, _, _ in safe:
                try:
                    _permanent_delete(p)
                except OSError as e:
                    failed.append((p, str(e)))
        else:
            todo = [long_path(os.path.abspath(p)) for p, _, _, _ in safe]
            failed_paths = _recycle_windows(todo)
            failed = [(p, "回收站操作失败") for p in failed_paths]
    else:
        if args.permanent:
            failed = []
            for p, _, _, _ in safe:
                try:
                    _permanent_delete(p)
                except OSError as e:
                    failed.append((p, str(e)))
        else:
            try:
                from send2trash import send2trash  # 可选依赖
            except ImportError:
                sys.exit("非 Windows 平台且未安装 send2trash，请使用 --permanent 或 pip install send2trash")
            failed = []
            for p, _, _, _ in safe:
                try:
                    send2trash(display_path(os.path.abspath(p)))
                except Exception as e:  # noqa: BLE001
                    failed.append((p, str(e)))

    # 统计实际释放量：删除成功的项
    failed_set = {os.path.normcase(os.path.abspath(p)) for p, _ in failed}
    freed = sum(sz for p, _, sz, _ in safe
                if os.path.normcase(os.path.abspath(p)) not in failed_set)

    log_path = os.path.join(os.path.dirname(plan_path), "deleted_log.csv")
    write_header = not os.path.exists(log_path)
    with open(log_path, "a", encoding="utf-8-sig", newline="") as f:
        w = csv.writer(f)
        if write_header:
            w.writerow(["time", "path", "kind", "size", "reason", "action", "result"])
        now = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
        for p, kind, size, reason in safe:
            key = os.path.normcase(os.path.abspath(p))
            ok = key not in failed_set
            w.writerow([now, display_path(os.path.abspath(p)), kind, size, reason, mode,
                        "ok" if ok else "failed"])

    print("\n完成：成功 %d 项，失败 %d 项。释放约 %s" % (
        len(safe) - len(failed), len(failed), human_size(freed)))
    if failed:
        print("失败项（前 10）：")
        for p, why in failed[:10]:
            print("  - %s  [%s]" % (display_path(p), why))
    print("删除日志：%s" % log_path)


# ---------------------------------------------------------------------------
# 命令行入口
# ---------------------------------------------------------------------------

def build_parser():
    p = argparse.ArgumentParser(
        prog="disk_analyzer.py",
        description="磁盘空间分析 / 清理计划生成工具（默认只读，删除需显式确认）",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""示例：
  python disk_analyzer.py scan "D:\\" --min-size 500MB --dupes
  python disk_analyzer.py scan "D:\\下载" --min-size 50MB --older-than 365 --out 下载报告
  python disk_analyzer.py apply disk_report/plan.csv
  python disk_analyzer.py apply disk_report/plan.csv --yes
""",
    )
    sub = p.add_subparsers(dest="cmd", required=True)

    s = sub.add_parser("scan", help="扫描目录并生成清理计划")
    s.add_argument("root", help="要扫描的目录，例如 D:\\ 或 D:\\下载")
    s.add_argument("--min-size", type=parse_size, default=50 * MB,
                   help="大文件/长期未用文件的体积阈值，默认 50MB")
    s.add_argument("--older-than", type=int, default=0, metavar="DAYS",
                   help="超过 N 天未修改的文件纳入候选，默认关闭（0）")
    s.add_argument("--dupes", action="store_true", help="检测重复文件（耗时，读文件内容）")
    s.add_argument("--min-dup-size", type=parse_size, default=1 * MB,
                   help="参与重复检测的最小文件，默认 1MB")
    s.add_argument("--top", type=int, default=15, help="各类排行榜显示数量，默认 15")
    s.add_argument("--exclude", action="append", default=[], metavar="PATTERN",
                   help="排除的目录/文件名通配符，可重复或用逗号分隔，如 *.git, node_modules")
    s.add_argument("--out", default="disk_report", help="报告输出目录，默认 ./disk_report")

    a = sub.add_parser("apply", help="按 plan.csv 删除（默认仅预演）")
    a.add_argument("plan", help="scan 生成的 plan.csv")
    a.add_argument("--yes", action="store_true", help="确认真正执行删除（否则只预演）")
    a.add_argument("--permanent", action="store_true",
                   help="彻底删除；默认送回收站（Windows 可还原）")
    return p


def main():
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass

    global PROTECTED_PREFIXES
    PROTECTED_PREFIXES = build_protected_prefixes()

    args = build_parser().parse_args()
    if args.cmd == "scan":
        cmd_scan(args)
    elif args.cmd == "apply":
        cmd_apply(args)


if __name__ == "__main__":
    main()
