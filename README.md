# GifCam GPUI

用 Rust 和 GPUI 独立开发的 Windows 录屏工具。框选屏幕、选择窗口或录制全屏，停止后即可预览动图、查看文件大小，再保存为 GIF 或 WebP。

**[下载 Windows x64 版](https://github.com/487666123/GifCamGPUI/releases/latest/download/GifCamGPUI.exe)** · [版本记录](https://github.com/487666123/GifCamGPUI/releases) · [使用指南](docs/usage.md)

## 快速开始

适用于 Windows 10 版本 2004 及以上或 Windows 11（x64）。下载后双击 `GifCamGPUI.exe`，无需安装。界面支持简体中文和英文。

1. 拖动录制框调整范围，或在「录制」菜单里选择全屏或指定窗口。
2. 按空格开始录制，再按一次停止。继续录制会追加到当前内容，按 `Ctrl+N` 新建。
3. 按 `Ctrl+P` 预览，按 `Ctrl+S` 保存。默认格式是 GIF，可在「保存」菜单中切换为 WebP。

GIF 编码已内置。生成 WebP、MP4 或 AVI 需要将 [FFmpeg](https://ffmpeg.org/download.html) 的 `bin` 目录加入 `PATH`，其中 WebP 动图需要 `libwebp_anim` 编码器。录制不含音频。

## 常用快捷键

| 操作 | 快捷键 |
| --- | --- |
| 框选区域 / 切换全屏 / 选择窗口 | `Ctrl+D` / `Ctrl+F` / `Ctrl+W` |
| 开始或停止录制 | 空格 / `Ctrl+R` |
| 切换帧率预设 | `F1` / `F2` / `F3` |
| 打开已有 GIF / 打开设置 | `Ctrl+O` / `Ctrl+U` |

录制时间较长或分辨率较高时，建议提前在「录制」菜单中开启「硬盘缓存」，并为临时文件预留足够空间。默认使用内存缓存，达到上限时会停止录制并保留已有内容。

## 从源码构建

安装 Rust MSVC 工具链、Visual Studio C++ 构建工具和 Windows SDK，在项目目录执行：

```powershell
cargo build --profile compact --locked
```

生成的程序位于 `target\compact\gifcam-gpui.exe`。
