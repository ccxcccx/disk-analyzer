# disk-analyzer GUI（Rust 版）

Python 版 `disk_analyzer.py` 的 Rust + GUI 重写：同样「只读扫描 → 可审阅计划 → 安全删除」的三段式流程，但带图形界面、并行扫描，单个 exe 即可运行。

## 界面

默认浅色（白底），右上角可切换深色。

- **概览**：总体积、文件/目录数、读取失败/跳过链接数、可释放占比、按类型分布、扩展名 Top、占用最大的目录（递归汇总）与文件，左右双栏排布
- **清理计划**：表格按风险着色（色块 + 文字双编码），支持搜索、逐项勾选、按风险筛选、「只勾低风险」、导出 CSV。工具栏第二行右侧是「删除已选（N 项，体积）」，未勾选时为灰色禁用态，勾选后变为红色主操作按钮；批量勾选按钮留在同一行左侧
- **删除结果**：成功 / 失败 / 跳过明细

扫描与删除都在后台线程执行，界面实时显示进度并可随时停止。

## 环境要求

- Rust 工具链，GNU 目标（`stable-x86_64-pc-windows-gnu`）
- MinGW-w64 的 `gcc`（用于编译兼容补丁）
- 依赖从 [rsproxy](https://rsproxy.cn) 镜像拉取，见 `.cargo/config.toml`；如不需要镜像可删除该文件

## 构建

```bat
build.bat            :: release
build.bat debug      :: debug
```

产物：`target\release\disk-analyzer-gui.exe`（约 4.8 MB，无运行时依赖）。

`build.bat` 里的 `RUSTUP_HOME` / `CARGO_HOME` / `GCC` 是按本机路径写的，换机器需要改这三行；
或者直接用系统里已配置好的环境手动执行：

```bash
gcc -c -O2 -o compat/woa_shim.o compat/woa_shim.c
export RUSTFLAGS="-C link-arg=-Wl,--wrap=WaitOnAddress -C link-arg=-Wl,--wrap=WakeByAddressSingle -C link-arg=-Wl,--wrap=WakeByAddressAll -C link-arg=$PWD/compat/woa_shim.o"
cargo build --release
```

## 命令行参数

```bash
disk-analyzer-gui.exe                                  # 打开界面
disk-analyzer-gui.exe --scan "D:\下载"                 # 打开界面并立即扫描该目录
disk-analyzer-gui.exe --scan "D:\下载" --tab overview  # 扫描后停在指定页（overview/plan/result）
disk-analyzer-gui.exe --dark                           # 以深色主题启动（界面内也可随时切换）
disk-analyzer-gui.exe --check-all                      # 扫描后预勾选全部候选（演示/截图用）
disk-analyzer-gui.exe --selftest "D:\下载"             # 无界面自检，打印扫描结果
disk-analyzer-gui.exe --selftest "D:\下载" --delete    # 额外测试删除最低风险项
```

`--selftest` 不需要图形环境，可用于构建后的自动验证。

## 配色

颜色不是随手挑的，深色与浅色是两套各自选定的色阶，文字与背景的对比度按 WCAG 计算：

- 正文 16.9:1，次要文字 7.7:1，弱化文字 4.8:1（浅色，白底）
- 风险等级另用「色块 + 文字」双编码——红/橙/绿对红绿色弱用户本来就难分辨，不能只靠色相
- 表格斑马纹、表头、边框都取同一套中性灰阶，不额外引入颜色
- 表格里「已勾选」的行用浅色底（浅色主题 `#e3ecf7`、深色主题 `#233650`）而不是 egui 默认的深蓝选中色，后者会把整行文字盖住

色值集中在 `src/theme.rs` 的 `Palette`，改主题只改这一个文件。

## 规则与安全

判断规则与 Python 版一致：

| 类别 | 条件 | 风险 |
|---|---|---|
| 临时文件 | `Thumbs.db`、`~$*`、`*.tmp/.bak/.crdownload/.dmp` 等 | 低 |
| 缓存/临时目录 | `__pycache__`、`node_modules`、`.cache`、`temp` 等 | 中 |
| 安装包/镜像 | `.msi/.iso/.img/.dmg/.apk/.appx` | 中 |
| 长期未修改 | 超过 N 天且大于阈值 | 中 |
| 重复文件 | 内容完全相同，保留最旧一份 | 中 |
| 超大文件 | 大于阈值 | 高 |

安全机制：

- 扫描只读，不修改任何文件
- 勾选后仍需二次确认弹窗；默认**移入回收站**，可还原
- 删除前复核：文件已不存在或大小变化则跳过
- 系统保护：`C:\Windows`、`Program Files`、`pagefile.sys` 等永不列入计划，执行时再次拦截
- 不跟随符号链接 / junction，避免死循环
- 重复文件先按大小分组，再比首 64KB 哈希，最后逐字节精确比对

## Windows 兼容性说明

`compat/woa_shim.c` 解决一个具体问题：部分 Windows 10（如 19045 的某些版本）的
`kernel32.dll` 不导出 `WaitOnAddress` / `WakeByAddress*`，而 Rust 的 GNU 标准库把
这些符号导入到 `KERNEL32.dll`，导致程序一启动就报 `0xc0000139`
`STATUS_ENTRYPOINT_NOT_FOUND`（连 cargo 的 build script 都跑不起来）。

补丁用链接器的 `--wrap` 把调用转发到 `kernelbase.dll`（Vista 起一直存在）。
如果你的目标机器不受影响，可以去掉这个补丁直接构建。

## 结构

```
src/core.rs    扫描、规则、重复检测、删除
src/main.rs    egui 界面
src/theme.rs   配色、排版、通用控件样式
compat/        Windows 符号兼容补丁
build.bat      构建脚本
```

## 许可证

MIT
