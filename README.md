# MyLink

轻量、低延迟的 **Windows → macOS** 局域网键鼠共享工具（纯 Rust 从零实现，MVP 最小闭环）。

## 核心特性（Phase 1 MVP）

- **单向极简架构**：主力键鼠插在 Windows 上，平滑穿边控制 macOS，零延迟穿回 Windows。
- **TCP + TLS 1.3 加密传输（`TCP_NODELAY`）**：所有键鼠流量全程 TLS 1.3 加密，结合 6 位 PIN 码与证书指纹双向认证；彻底免疫家用路由器 UDP 洪泛限流/黑洞问题，搭配双端 125Hz 指针合并兼顾低延迟与稳定性。
- **局域网自动发现**：基于 mDNS（`_mylink._tcp.local.`），也支持 `--peer <MAC_IP:24800>` 直连。
- **Mac 双持键位预设**：
  - `ctrl-as-cmd`（默认）：Windows `Ctrl` → macOS `Command`（完美保留 `Ctrl+C/V/W/T` 习惯），`Win` → `Ctrl`，`Alt` → `Option`。
  - `alt-as-cmd`：Windows `Alt` → macOS `Command`（还原 Mac 空格旁拇指位置），`Win` → `Option`。
  - `physical`：物理键位 1:1 透传。
- **防卡键与崩溃安全**：
  - Windows 端使用透明顶层遮罩窗口隐藏光标，进程异常退出时系统光标自动恢复。
  - 连接断开后自动回收 Windows 焦点，macOS 端释放所有按下的键与鼠标键。TCP 保活 + 2 秒心跳探测（12 秒超时回收），断连后自动重连且 Mac 端秒级抢占旧会话。
  - 内置紧急逃生快捷键：`Ctrl + Alt + Shift + Esc`（强制回收焦点到 Windows）；快速切换快捷键：`Ctrl + Alt + Shift + Tab`。

## 编译指南

### 1. Windows（控制端）

```powershell
cargo build --release --bin mylink
# 产物：target\release\mylink.exe
```

### 2. macOS（被控端）

将本仓库同步/复制到 Mac，安装 Rust (`https://rustup.rs`) 后执行：

```bash
cargo build --release --bin mylink
# 产物：target/release/mylink
```

> **macOS 权限要求**：首次运行需在「系统设置 → 隐私与安全性 → 辅助功能（Accessibility）」中勾选你的终端（Terminal / iTerm2 / Warp）或 `mylink` 可执行文件，否则无法注入鼠标和键盘事件。

## 快速使用

### 第一步：在 macOS 启动接收端

```bash
./target/release/mylink receiver
# 可选固定 PIN 码与滚轮方向：
# ./target/release/mylink receiver --pin 123456 --natural-scroll
```

终端会打印 6 位配对 PIN 码（例如 `482910`）。

### 第二步：在 Windows 启动主控端

```powershell
# 自动通过 mDNS 发现局域网内的 Mac（默认 Mac 在 Windows 右侧）
.\target\release\mylink.exe host --pin 482910

# 如果 Mac 在左侧，或公司网络禁用 mDNS 需指定 IP：
.\target\release\mylink.exe host --pin 482910 --edge left --peer 192.168.1.50:24800

# 自定义速度与键位预设：
.\target\release\mylink.exe host --pin 482910 --keymap ctrl-as-cmd --speed 1.0 --scroll-speed 1.0
```

> **Windows 防火墙提示**：首次运行时请在弹窗中允许 `mylink.exe` 访问专用网络（或放行 TCP 24800 端口）。

## 常用快捷键

| 快捷键 | 作用 |
| :--- | :--- |
| 鼠标推过屏幕边缘 | 在 Windows 与 macOS 之间无缝切换 |
| `Ctrl + Alt + Shift + Tab` | 一键切换当前控制目标（Windows ↔ macOS） |
| `Ctrl + Alt + Shift + Esc` | 紧急退出远程控制，强制收回本机键鼠与光标 |
