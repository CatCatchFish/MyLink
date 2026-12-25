# MyLink

把键盘和鼠标接在 Windows 上，通过局域网控制 Mac。支持从 Windows 四个方向中的一个穿屏，再沿原边返回。当前只支持 Windows 主控、macOS 接收。两端请使用同一版源码。

## 启动

### 1. 在 Mac 上启动接收端

解压 MyLink-source.zip，在包含 Cargo.toml 的目录打开终端。安装 [Rust](https://rustup.rs) 和 Xcode Command Line Tools 后执行

```bash
cargo build --locked --release --bin mylink
./target/release/mylink receiver
```

在「系统设置 → 隐私与安全性 → 辅助功能」中为运行程序的终端或 mylink 授权。如果提示权限不足，授权后重启终端和接收端。接收端会显示随机六位 PIN，程序不会把 PIN 写入日志。只在可信局域网内使用，避免将接收端暴露到公网。

### 2. 在 Windows 上启动主控端

在 mylink.exe 所在目录打开 PowerShell。将示例 PIN 换成 Mac 当前显示的数字。

```powershell
.\mylink.exe host --pin 482910
```

默认使用 mDNS 发现 Mac，Mac 位于 Windows 右侧。如果发现失败，指定 Mac 的局域网 IP 和端口。例如 Mac 在左侧时执行

```powershell
.\mylink.exe host --pin 482910 --edge left --peer 192.168.1.50:24800
```

从源码编译 Windows 版也可用 `cargo build --locked --release --bin mylink`，产物位于 `target\release\mylink.exe`。

## 操作与调节

| 操作 | 效果 |
| --- | --- |
| 推过指定屏幕边缘 | 切换屏幕。按住鼠标拖拽时暂停穿屏 |
| Ctrl + Alt + Shift + Tab | 切换焦点，长按只触发一次 |
| Ctrl + Alt + Shift + Esc | 紧急返回 Windows |
| 在本机终端按 Ctrl+C | 退出本机程序。主控端请先返回 Windows |

- `--edge left/right/top/bottom` 指定 Mac 在 Windows 的哪一侧，四选一。
- `--edge-resistance 6` 增加穿屏阻力，默认 2 像素。误触时可调高。
- `--speed 0.8 --scroll-speed 0.8` 降低指针和滚动速度，两项默认均为 1。反向滚动可在 Mac 启动时加 `--natural-scroll`。
- `--keymap ctrl-as-cmd` 默认将 Ctrl 映射为 Command、Win 映射为 Control。可选 `alt-as-cmd` 或 `physical`。
- 调整显示器布局或分辨率后请重启两端，重新读取屏幕信息。

## 连接与资源

- TCP + TLS 1.3，默认由 Mac 监听 TCP 24800。连接失败时检查两端是否在同一个局域网、接收端防火墙和当前 PIN。重启 Mac 接收端后，若 PIN 已改变，请使用新 PIN 重启 Windows 主控。
- 主控每 2 秒发送一次心跳。连续 12 秒未收到心跳或应答时结束会话，单次会话写入超时为 3 秒。主控归还本地焦点，等待 2 秒后重试。接收端清空积压输入并释放按键和鼠标键。
- 各端输入队列上限 256 条。相邻移动合并，持续移动按约 8 毫秒间隔发送，点击和键盘事件会提前发送之前的移动。队列满时中断会话，避免漏掉抬键后继续操作。
- 日志位于启动目录的 `mylink-host.log` 和 `mylink-receiver.log`。掉线时对照两端同一时间的日志。心跳超时只说明未及时收到回应，仍需检查网络、系统休眠和进程状态。

## 验证

```bash
cargo test --workspace --locked
cargo test --locked --release -p mylink-cli --bin mylink heartbeat_soak -- --ignored
# 以下测试仅在有桌面及辅助功能权限的 Mac 上运行
cargo test --locked -p mylink-cli --test receiver -- --ignored
```

回环测试在同一进程运行两端 TLS 会话，5 秒内提交 2500 次移动，空闲 14 秒后验证累计位移和焦点切换。测试不会调用系统键鼠钩子或注入事件。双机验收时请另测连续穿屏、组合键、双击、拖拽、按住修饰键时断网，以及重连后的首次点击。
