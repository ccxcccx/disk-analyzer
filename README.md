# disk-analyzer 磁盘清理分析工具

一个**只读优先、可审计**的磁盘空间分析工具：扫描目录 → 生成可编辑的清理计划 → 人工确认 → 安全删除（默认进回收站）。

提供两个版本，规则与安全机制一致：

| 版本 | 位置 | 形态 |
|---|---|---|
| **Python 命令行版** | [`disk_analyzer.py`](disk_analyzer.py) | 单文件脚本，无第三方依赖，Windows / Linux / macOS |
| **Rust 图形版** | [`rust/`](rust/) | 原生 GUI，并行扫描，单个 exe，见 [rust/README.md](rust/README.md) |

[English](#english) | [中文](#中文)

---

## 为什么用它

`du` / WizTree 告诉你哪里大，但不告诉你**哪些能删**。这个工具把"分析"和"删除"拆成两段：

1. **扫描只读**，输出清理计划，每项都写明判断依据（临时文件、缓存目录、安装包、重复文件、长期未修改……）和风险等级；
2. 你逐行确认——命令行版改 `plan.csv` 的 `delete` 列，GUI 版直接勾选；
3. 删除前先**预演**，真正删除时默认**进回收站**，并记删除日志。

删错了能还原，删过什么有账可查。

## 功能

- **占用分析**：按文件类型、扩展名、最大目录（递归汇总）、最大文件排名
- **垃圾识别**：临时文件（`.tmp`、`~$` 开头、`.crdownload`、`.dmp`…）、缓存目录（`__pycache__`、`node_modules`、`cache`、`temp`…）
- **重复文件**：大小 → 首 64KB 哈希 → 全量比对三级校验，每组自动保留最旧的一份
- **陈旧文件**：超过 N 天未修改的大文件
- **安装包/镜像**：`.iso` `.msi` `.dmg` `.apk` 等
- **安全删除**：回收站 / 彻底删除、大小变动复核、系统路径保护、删除日志

## 图形界面版（Rust）

```bat
cd rust
build.bat
target\release\disk-analyzer-gui.exe --scan "D:\下载"
```

界面默认浅色（白底，可切深色），分三页：**概览**（体积分布、最大目录/文件）、**清理计划**（可勾选表格，按风险着色，支持搜索/筛选/导出 CSV）、**删除结果**。详见 [rust/README.md](rust/README.md)。

## 安装

```bash
git clone https://github.com/ccxcccx/disk-analyzer.git
cd disk-analyzer
python disk_analyzer.py --help
```

Windows 下如需删除到回收站，无需额外依赖（调用系统 Shell API）。非 Windows 平台若不使用 `--permanent`，需安装 [`send2trash`](https://pypi.org/project/Send2Trash/)：

```bash
pip install send2trash
```

## 快速开始

```bash
# 1. 扫描（只读，不会改动任何文件）
python disk_analyzer.py scan "D:\下载"

# 2. 打开 disk_report/plan.csv，把确认要删的行 delete 列从 no 改成 yes

# 3. 预演（不加 --yes 就不会删任何东西）
python disk_analyzer.py apply disk_report/plan.csv

# 4. 真正删除 —— 默认进回收站，可还原
python disk_analyzer.py apply disk_report/plan.csv --yes
```

## 命令说明

### `scan` —— 扫描并生成清理计划

```bash
python disk_analyzer.py scan <目录> [选项]
```

| 选项 | 默认值 | 说明 |
|---|---|---|
| `--min-size SIZE` | `50MB` | 大文件/陈旧文件的体积阈值，支持 `B / KB / MB / GB / TB` |
| `--older-than DAYS` | `0`（关闭） | 超过 N 天未修改且大于 `--min-size` 的文件纳入候选 |
| `--dupes` | 关闭 | 检测重复文件（需读文件内容，较慢） |
| `--min-dup-size SIZE` | `1MB` | 参与重复检测的最小文件 |
| `--top N` | `15` | 各排行榜显示条数 |
| `--exclude PATTERN` | 无 | 排除目录/文件名通配符，逗号分隔或重复传参 |
| `--out DIR` | `disk_report` | 报告输出目录 |

示例：

```bash
# 全盘找 500MB 以上的大文件
python disk_analyzer.py scan "D:\" --min-size 500MB --top 30

# 清理一年没动过的东西
python disk_analyzer.py scan "D:\" --min-size 100MB --older-than 365

# 下载目录查重复
python disk_analyzer.py scan "D:\下载" --min-size 20MB --dupes

# 扫描代码目录，排除版本库和依赖
python disk_analyzer.py scan "D:\workspace" --exclude "*.git,node_modules,venv" --min-size 10MB
```

### `apply` —— 按计划删除

```bash
python disk_analyzer.py apply <plan.csv> [--yes] [--permanent]
```

| 选项 | 说明 |
|---|---|
| 不加 `--yes` | **预演**：只列出将删除的项，不做任何改动 |
| `--yes` | 执行删除，默认**移到回收站**（Windows 可还原） |
| `--yes --permanent` | 彻底删除，**不可恢复** |

执行时会自动复核：

- 路径不存在 → 跳过
- 文件大小与扫描时不一致（已被改动）→ 跳过
- 系统保护路径（`C:\Windows`、`Program Files`、`pagefile.sys` 等）→ 拒绝
- 目录类型按整目录删除

## 输出文件

运行 `scan` 后在 `--out` 目录（默认 `./disk_report/`）生成：

| 文件 | 内容 |
|---|---|
| `plan.csv` | **清理计划**：路径、类型、大小、修改时间、类别、判断依据、风险等级、`delete` 列（默认 `no`） |
| `summary.json` | 机器可读的扫描摘要，便于二次处理 |
| `report.txt` | 终端报告的文字版 |
| `deleted_log.csv` | `apply` 的删除日志（时间、路径、结果） |

`plan.csv` 各列含义：

| 列 | 说明 |
|---|---|
| `path` | 文件/目录绝对路径 |
| `kind` | `file` 或 `dir` |
| `size` / `size_h` | 字节数 / 可读大小 |
| `mtime` | 最后修改时间 |
| `category` | 文件类型（视频、压缩包、安装包……） |
| `reason` | 判断依据，多条以 `;` 分隔 |
| `risk` | `低` / `中` / `高` |
| `delete` | **需要你改的列**：`no` → `yes` |

`delete` 列也接受 `y`、`1`、`true`、`是`。

## 判断规则

| 类别 | 触发条件 | 风险 |
|---|---|---|
| 临时文件 | `Thumbs.db`、`~$*`、`*.tmp`、`*.bak`、`*.crdownload`、`*.dmp` 等 | 低 |
| 缓存/临时目录 | `__pycache__`、`.cache`、`node_modules`、`temp`、`.gradle` 等 | 中 |
| 安装包/镜像 | `.msi` `.msix` `.iso` `.img` `.dmg` `.pkg` `.apk` `.appx` | 中 |
| 长期未修改 | 超过 `--older-than` 天且大于 `--min-size` | 中 |
| 重复文件 | 内容完全相同，保留最旧的一份 | 中 |
| 超大文件 | 大于 `--min-size` | 高 |

> `risk=高` 只表示"体积大"，**不代表能删**，务必逐项确认。

## 安全设计

- **两段式确认**：扫描绝不删除；必须在 CSV 里逐行标记
- **默认回收站**：Windows 走 `SHFileOperationW`，删除可还原；`--permanent` 才真删
- **系统保护**：系统目录与关键文件永不列入计划，执行时二次拦截
- **删除前复核**：文件大小变化则跳过，避免删到正在写入的文件
- **不跟随链接**：跳过 junction / symlink，避免死循环和误删链接目标
- **长路径支持**：Windows 下自动加 `\\?\` 前缀，突破 260 字符限制
- **全程留痕**：删除结果写入 `deleted_log.csv`

## 配置文件（可选）

如果把脚本改成可执行文件并加入 `PATH`，可自定义跳过规则：

```python
# disk_analyzer.py 顶部
SKIP_DIR_NAMES = {"$recycle.bin", "system volume information", "winsxs"}
JUNK_DIR_NAMES = {"node_modules", "cache", "temp", ...}
```

## 常见问题

**Q：扫描 C 盘很慢 / 报很多权限错误？**
正常。系统目录有权限限制，脚本会跳过并提示数量。建议先扫用户目录，或加 `--exclude` 排除系统路径。加 `--dupes` 会更慢，因为要读取文件内容。

**Q：删完发现空间没变？**
默认是移入回收站，回收站仍占空间。清空回收站或下次使用 `--permanent`。

**Q：路径里带空格或反斜杠结尾？**
加引号。PowerShell 中 `"D:\"` 可能被转义，写成 `"D:\\"` 或 `'D:\'`。

**Q：`plan.csv` 中文乱码？**
文件是 UTF-8 with BOM，Excel 直接双击应正常。若用旧版 Excel，请用「数据 → 从文本导入」。

## 许可证

[MIT](LICENSE)

---

<a id="english"></a>

## English

**disk-analyzer** turns disk-usage scanning into a reviewable cleanup plan. Two implementations share the same rules and safety model:

- `disk_analyzer.py` — stdlib-only Python CLI (Windows/Linux/macOS)
- `rust/` — native GUI built with egui (parallel scanning, single exe)

```bash
python disk_analyzer.py scan "D:\Downloads" --min-size 50MB --dupes   # read-only scan
# edit disk_report/plan.csv: set delete=yes on rows you want gone
python disk_analyzer.py apply disk_report/plan.csv                     # dry run
python disk_analyzer.py apply disk_report/plan.csv --yes               # send to Recycle Bin
```

- **Analysis**: usage by file type, extension, largest directories/files
- **Candidates**: temp files, cache dirs, installers, duplicates, stale large files
- **Safety**: read-only scan → editable plan → dry-run → recycle bin by default, with delete log; system paths and reparse points are protected

Requires Python 3.9+. On Linux/macOS, install `send2trash` if you don't use `--permanent`.

The GUI version lives in [`rust/`](rust/README.md).

Licensed under MIT.
