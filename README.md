<p align="center">
  <img src="assets/icon.png" width="112" alt="VividCar icon">
</p>

<h1 align="center">VividCar · 车载音乐转换器</h1>

<p align="center">
把网易云音乐的加密文件 <code>.ncm</code> 一键转换为车载音响、车机、播放器都能直接播放的音频。<br>
内置 ffmpeg 与 AVS3-P3（Audio Vivid / 菁彩声）解码插件，单个 exe 开箱即用，无需安装、不写注册表、不生成配置文件。
</p>

![空闲界面](docs/screenshots/idle.png)

## 它能做什么

| 能力 | 说明 |
|---|---|
| **解密 NCM** | 支持标准 NCM、沉浸声布局（封面插在音频负载前）、偏移扫描定位负载，以及无填充密钥块 |
| **识别编码** | MP3、FLAC、AVS3-P3（菁彩声）、E-AC-3、AC-3、PCM、AAC、ALAC |
| **输出格式** | M4A（AAC-LC）、FLAC、MP3、ALAC、WavPack、E-AC-3、TrueHD、DTS、Opus、WAV，以及自动逐级降级的兼容模式 |
| **沉浸声转换** | 12 声道 AVS3-P3 可降混为 7.1 / 5.1 / 立体声，或按所选编码重新编码 |
| **无损直通** | 源音频已经是目标格式（如 FLAC → FLAC）时直接重封装，不重新编码，流式读写零中间文件 |
| **封面** | 自动写入内嵌封面；也可选择在线获取封面，或仅用容器自带图片 |
| **歌词** | 自动识别同名 `.lrc` 与内嵌歌词（UTF-8 / UTF-16 / GBK），写入音频标签并生成同目录 `.lrc` |
| **批量处理** | 多选文件或直接拖入整个文件夹（含子目录），默认 4 个任务并发，可随时取消 |
| **安全输出** | 不同文件夹里的同名歌曲自动改名为 `歌曲 (2).m4a`，不会互相覆盖 |

## 支持的输出格式

| 格式 | 扩展名 | 适用场景 |
|---|---|---|
| M4A 高码率（AAC-LC，默认 768 kbps） | `.m4a` | 车机 / 车载最通用，支持 7.1 环绕 |
| FLAC（无损） | `.flac` | 已是 FLAC 直接重封装；沉浸声转 7.1 无损保存 |
| MP3 | `.mp3` | 兼容性最广，自动立体声（内置 `mp3_mf` 编码器） |
| 兼容模式（自动） | 随编码而定 | 按 WavPack → TrueHD → E-AC-3 → DTS → FLAC → ALAC → Opus → AAC → MP3 逐档降级并校验实际声道数 |
| 其他编码 | `.m4a` / `.mka` / `.wav` 等 | ALAC、WavPack、E-AC-3、TrueHD、DTS、Opus、WAV 16/24-bit |

## 使用说明

1. 双击 `VividCar.exe`，把 `.ncm` 文件或整个文件夹拖进窗口，或点「添加文件 / 添加文件夹」。
2. 队列会逐首显示编码、声道数、是否带内嵌封面，状态变为「就绪」。
3. 在右侧「转换设置」中选择输出格式、声道、码率、采样率、封面与歌词，并选择输出文件夹（留空则输出到源文件同目录）。
4. 点右下角「开始转换」。转换中按钮左侧会出现红色「取消」，可随时中断；底部状态栏与每首歌的卡片上都有进度。

![完成界面](docs/screenshots/done.png)

**默认设置**：M4A 高码率 · AAC-LC 768 kbps · 7.1 声道 · 44.1 kHz · 内嵌封面 · 内外置歌词 · 4 并发。
程序不保存设置文件，每次启动都从这套默认值开始；设置只影响本次运行。

**高级设置**（折叠）：强制重新编码、硬件加速（Windows Media Foundation 等）、FLAC 压缩级别（0–12）、提取裸基本流（`.av3a` / `.eac3` 等）、保留临时文件（排查用）。

**日志**：底部「运行日志」面板实时显示每首歌的转换计划、编码器、耗时与错误原因，支持一键复制；可用右上角「隐藏日志 / 运行日志」切换。

## 常见问题

**转换提示缺少 AVS3 解码插件？**
内置 ffmpeg 的菁彩声解码器依赖同目录的 `libAVS3AudioDec.so` 插件。正常情况下它随程序一起解压到 `%LOCALAPPDATA%\VividCar\ffmpeg\v1-<大小>\`，不需要手动处理；若该目录被清理工具删除，重新启动程序会自动重新解压。

**MP3 输出没有用 LAME？**
内置 ffmpeg 是带 AVS3 解码的精简构建，不含 libmp3lame，程序会自动改用 Windows Media Foundation 的 `mp3_mf` 编码器，开箱即可输出 MP3。

**转换失败怎么看原因？**
查看底部运行日志里标红的 `failed` 行，常见原因有输出目录无写入权限、磁盘空间不足、源文件损坏；日志面板可一键复制用于排查。

**为什么程序目录下没有配置文件？**
VividCar 是绿色单文件程序，不保存设置、不写注册表；唯一的缓存是首次运行时解压到 `%LOCALAPPDATA%\VividCar\ffmpeg\` 的内置解码引擎（约 36 MB，后续启动只校验文件长度）。

**同名歌曲会覆盖吗？**
不会。同一批次里不同文件夹的同名文件会自动加序号（`歌曲 (2).m4a`），同一首歌重复转换则覆盖上一次的输出。

## 内置解码引擎

`assets/ffmpeg/` 中的 19 个文件（`ffmpeg.exe`、`ffprobe.exe`、FFmpeg 运行库、`SDL2.dll`、`libAVS3AudioDec.so` 等）在编译期嵌入可执行文件：

- 首次运行时解压到 `%LOCALAPPDATA%\VividCar\ffmpeg\v1-<总字节数>\`（按文件长度校验，先写 `.tmp` 再原子改名，多实例同时启动也安全）；
- 之后启动只校验文件长度，不再重复解压；
- `libAVS3AudioDec.so` 虽以 `.so` 命名，实际是 Windows PE DLL，由 `avcodec` 运行时从 ffmpeg 同目录加载。

## 从源码构建

需要 Rust 稳定版工具链（Windows）。使用 GNU 工具链时需把自带 binutils 目录加入 PATH（含 `dlltool.exe`、`windres.exe`）：

```powershell
# 一键：测试 + 发布（产物在 dist\VividCar.exe）
.\build_release.ps1

# 手动
$env:PATH = "$env:USERPROFILE\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;$env:PATH"
cargo test --workspace
cargo build --release -p vividcar-gui
```

项目结构：

- `crates/vividcar-core` — 核心库：NCM 解密、格式探测、ID3v2 / FLAC / MP4 标签写入、歌词、封面、ffmpeg 调用、转换流水线
- `crates/vividcar-gui` — 桌面界面（eframe / egui 0.31 自绘控件）
- `assets/ffmpeg/` — 内置 ffmpeg 与 AVS3 解码插件
- `assets/icon.ico`、`tools/make_icon.py` — 应用图标及绘制脚本

## 许可

GPL-3.0-or-later，见 [LICENSE](LICENSE)。内置 ffmpeg 为 GPLv3 构建，仅用于个人对合法拥有的音乐做格式转换。
