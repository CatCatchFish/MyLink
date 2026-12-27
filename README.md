# MyLink

把键盘和鼠标接在 Windows 上，通过局域网控制 Mac。支持从 Windows 四个方向中的一个穿屏，再沿原边返回。提供**桌面端（`mylink-app`）**与**命令行端（`mylink`）**两种运行方式，两端请使用同一版源码。

## 桌面端（推荐，Windows 系统托盘 + macOS 菜单栏）

### 1. macOS 接收端桌面应用

```bash
git pull --ff-only origin main
cargo build --locked --release --bin mylink-app
./target/release/mylink-app
```

- 自动生成并记住固定 6 位配对 PIN（配置保存在 `~/Library/Application Support/MyLink/config.json`），支持一键复制、自定义端口、查看本机局域网 IP、检测并一键跳转「辅助功能」授权页面。
- 关闭窗口自动最小化到 macOS 顶部菜单栏，后台持续监听。

### 2. Windows 主控端桌面应用

[下载 Windows x64 安装包](https://github.com/CatCatchFish/MyLink/raw/refs/heads/windows-downloads/MyLink-Setup-x64.exe) · [查看 SHA-256 校验值](https://github.com/CatCatchFish/MyLink/blob/windows-downloads/SHA256SUMS.txt)

升级时先从托盘退出 MyLink，再运行安装程序。默认安装到当前用户的 `%LOCALAPPDATA%\Programs\MyLink`，保留配对信息和屏幕布局。安装包未进行代码签名。

也可以从源码运行：

```powershell
cargo build --locked --release --bin mylink-app
.\target\release\mylink-app.exe
```

打包时先运行 `cargo build --locked --release --bin mylink-app --bin mylink`，再用 Inno Setup 6 编译 `scripts\MyLink.iss`，得到 `target\installer\MyLink-Setup-x64.exe`。

- **macOS 系统设置风格界面**：顶部导航栏 + 分组卡片，支持浅色 / 深色主题切换。
- **双向剪切板共享**：Windows 与 macOS 之间自动通过 TLS 1.3 加密通道同步复制的文本内容（支持一键开关，内置 SHA-256 防回环）。
- **启动方式**：Windows 双击程序时始终打开设备连接页。需要静默启动时，在偏好设置中打开「后台启动时收进托盘」，通过 `mylink-app.exe --background` 启动。
- **系统托盘**：关闭窗口自动隐藏到右下角系统托盘（无黑框控制台），单击/双击托盘图标恢复窗口，右键支持「暂停/恢复穿屏」「切换屏幕」「退出」（退出时自动清理托盘图标）。
- **可视化拖拽屏幕布局**：直接在界面上拖动 `macOS` 屏幕到 Windows 的左/右/上/下四侧，并可上下/左右微调偏移量，修改即时生效无需重连；所有配置自动保存到 `%APPDATA%\MyLink\config.json`。

### 壁纸预览与屏幕布局

新版 Windows 桌面端在「屏幕布局」中展示主显示器的静态壁纸，两块屏幕按画布大小和相对位置缩放。可拖动 Mac 预览调整位置。Windows 在本机读取壁纸，Mac 在启动接收时获取壁纸路径，首次连接后生成并缓存预览。若更换了壁纸，请重新启动接收并重连以刷新。

Mac 默认启用「偏好 → 屏幕预览 → 向已配对的 Windows 共享壁纸」。仅当两端支持预览且配对成功后，Mac 才通过 TLS 发送一张最长边 400 像素、最大 64 KiB 的 JPEG 缩略图。不截取桌面窗口，不传输文件路径或原图。旧版客户端、动态壁纸、无法读取图片或关闭共享时，以内置渐变图代替对应预览。

### 桌面端连接排查

- Mac 首页显示「等待 Windows 连接」后再连接。若未启动，请先检查「辅助功能」授权和监听端口。Windows 可将 Mac 首页复制的直连地址粘贴到「直连地址」，留空会自动发现设备。
- 在 Mac 的「偏好」中修改配对码或端口后，点击「应用更改」。如果新端口被占用，原端口会继续监听。不要同时用桌面端和命令行端监听同一端口。
- 两端首页会显示连接时长和本次运行的断开次数。展开「技术详情」可查看具体错误。桌面端的告警日志为 Mac 的 `~/Library/Application Support/MyLink/mylink-error.log` 和 Windows 的 `%APPDATA%\MyLink\mylink-error.log`，时间使用 UTC。

## 命令行启动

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

两端都更新后，Windows 的「Mac 功能键」默认开启。焦点在 Mac 时，单按 F1/F2 调节亮度，F7/F8/F9 切换上一首、播放或暂停、下一首，F10/F11/F12 静音、降低或提高音量。F3–F6 和带修饰键的组合仍发送普通功能键。关闭此设置可把整排按键作为普通 F1–F12 发送到 Mac。

桌面端共享键鼠时，在 0.65 秒内左右或上下连续大幅摇动鼠标三个来回，当前光标会短暂显示光环和拖尾。拖拽时暂停触发。可在两台电脑上分别关闭「摇动查找光标」。

| 操作 | 效果 |
| --- | --- |
| 推过指定屏幕边缘 | 切换屏幕。按住鼠标拖拽时暂停穿屏 |
| Ctrl + Alt + Shift + Tab | 切换焦点，长按只触发一次 |
| Ctrl + Alt + Shift + Esc | 紧急返回 Windows |
| 在本机终端按 Ctrl+C | 退出本机程序。主控端请先返回 Windows |

- `--edge left/right/top/bottom` 指定 Mac 在 Windows 的哪一侧，四选一。
- `--edge-resistance 6` 增加穿屏阻力，默认 2 像素。快速穿屏使用设置值，轻推时至少需要连续向外移动 8 像素。贴边滑动或停顿超过 100 毫秒会清空累计距离。设为 0 可关闭防误穿屏。
- `--speed 0.8 --scroll-speed 0.8` 降低指针和滚动速度，两项默认均为 1。反向滚动可在 Mac 启动时加 `--natural-scroll`。
- `--keymap ctrl-as-cmd` 默认将 Ctrl 映射为 Command、Win 映射为 Control。可选 `alt-as-cmd` 或 `physical`。
- 调整显示器布局或分辨率后请重启两端，重新读取屏幕信息。

## 连接与资源

- TCP + TLS 1.3，默认由 Mac 监听 TCP 24800。连接失败时检查两端是否在同一个局域网、接收端防火墙和当前 PIN。重启 Mac 接收端后，若 PIN 已改变，请使用新 PIN 重启 Windows 主控。
- 主控每 2 秒发送一次心跳。连续 12 秒没有收到完整消息时结束会话。若仍收到输入或其他消息，允许心跳或应答短暂延迟，距上一次心跳或应答最多 18 秒。单次写入超时为 3 秒。上一轮心跳未获应答时，主控暂停发送新的剪贴板分块，并将批处理模式下的连续移动发送间隔提高到至少 48 毫秒，心跳恢复后自动还原。主控归还本地焦点。接收端清空积压输入并释放按键和鼠标键。
- Windows 桌面端在断线后等待 1 秒再连接。连续失败后依次等待 2、4、8、12 秒，之后维持 12 秒，成功配对后重置。上述间隔不包括网络连接本身的耗时。可点击「立即重试」跳过等待。
- Mac 桌面端仅在已配对连接且使用外接电源时阻止系统因闲置而睡眠。显示器可以熄屏，仍可手动睡眠。改用电池、断开连接或退出时解除防休眠。可在终端运行 `pmset -g assertions` 查看 MyLink 的防休眠状态。
- Mac 从睡眠唤醒后，接收端清理旧会话并继续监听原端口，刷新屏幕信息、局域网地址和 mDNS 广播。网络尚未就绪时会短暂复查。已手动停止的接收服务不会自动开启。使用固定直连地址时，若 Mac 更换了 IP，请更新地址或清空地址以使用自动发现。
- 各端输入队列上限 256 条。相邻移动合并，队列满时中断会话，避免漏掉抬键后继续操作。
- 发送间隔超过 16 毫秒时，鼠标停下超过 140 毫秒再移动，前两个发送间隔缩短到约 16 毫秒，随后恢复设定值。点击、按键和滚轮可提前发送，并保留前后顺序。关闭批处理时，持续移动仍按约 8 毫秒间隔发送。
- 日志位于启动目录的 `mylink-host.log` 和 `mylink-receiver.log`。掉线时对照两端同一时间的日志。心跳超时只说明未及时收到回应，仍需检查网络、系统休眠和进程状态。

## 验证

```bash
cargo test --workspace --locked
cargo test --locked --release -p mylink-cli --lib heartbeat_soak -- --ignored
# 以下测试仅在有桌面及辅助功能权限的 Mac 上运行
cargo test --locked -p mylink-cli --test receiver -- --ignored
```

回环测试在同一进程运行两端 TLS 会话，5 秒内提交 2500 次移动，空闲 14 秒后验证累计位移和焦点切换。测试不会调用系统键鼠钩子或注入事件。双机验收时请另测连续穿屏、组合键、双击、拖拽、按住修饰键时断网，以及重连后的首次点击。

### 连续移动时卡住的排查

Windows 桌面版默认按 16 毫秒合并输入，旧版保存的 80 毫秒会在升级时迁移为 16 毫秒。网络不稳定时可在偏好设置中重新选择 80 毫秒。穿屏时会按顺序提前发送队列中的事件，Mac 会为边缘位置保留约 17 毫秒的显示时间。

在 Windows 命令行主控端追加 `--batch-ms 80` 可把相邻的键鼠事件和心跳合并为较少的 TLS 写入。Mac 接收端无需调整。该选项取值 0 到 100 毫秒，默认 0 保持原有发送方式。80 毫秒模式下持续移动约每秒更新 12 次，按键和点击也可能多等约 80 毫秒。持续发送按该间隔控制。空闲后允许一次提前写入，80 毫秒模式下最短间隔为 16 毫秒。若只有普通键松开事件，程序会给下一次按键保留提前发送的机会，仍按原顺序交付。

诊断时可在 Windows 启动前设置 `$env:RUST_LOG='info,mylink_cli::session=debug'`，观察心跳序号、TCP 已发送字节、在途字节和累计重传字节。调试日志会持续写盘，测试结束后恢复默认日志等级。日志时间为 UTC。

如需独立测试发包频率，先退出主控，保持 Mac 接收端运行。设置临时环境变量 `MYLINK_PIN` 为接收端 PIN 后运行 `cargo run --locked -p mylink-net --example heartbeat_probe -- 192.168.1.123:24800`，地址换成实际的 Mac 地址。可在地址后添加以空格分隔的测试间隔，例如 80 90，单位为毫秒。该测试会替换已有的会话，只发送心跳，不注入键鼠事件。结束后清除临时环境变量。心跳测试的回复流量比实际鼠标移动大，结果只用于比较同一链路下不同发送间隔的表现。

### Mac 本地平滑

使用 80 毫秒合并发送时，Windows 会把 80 毫秒内的轨迹按 16 毫秒自动采样为多段路径点打包在同一次 TLS 写入中发送（不增加发包频率），Mac 端默认自动平滑并按 120 Hz（8.33 ms）连续插值回放。更新前先按 Ctrl+C 退出旧接收端：

```bash
git pull --ff-only origin main
cargo build --locked --release --bin mylink
./target/release/mylink receiver
```

- 省略 `--smooth-ms` 时自动跟踪实测包间隔（80 毫秒批处理下约 83 毫秒匀速平滑，消除包间停顿与锯齿感），空闲后首次移动和 2 像素以内的微调立即响应，约 16 毫秒的连续移动分两步显示，间隔低于 13 毫秒的单点流直接输出。
- Mac 注入线程会自动提升至 `QOS_CLASS_USER_INTERACTIVE`，降低后台定时器合并造成的帧抖动；静止时无定时唤醒。
- 滚轮按方向和轴合并，不足半格的细小滚动直接处理。普通滚动分 4 至 5 步逐渐减速，每步间隔约 12 毫秒。反转、切换修饰键或移动指针时先结清上一段滚动。设置 `--smooth-ms 0` 也会关闭滚轮平滑。
- 如需手动指定平滑时长，可传入 `--smooth-ms`（0 到 120 毫秒，0 关闭平滑）。
- 如果要让已运行的 Windows 主控自动重连，Mac 重启时用 `--pin` 指定两端先前使用的同一配对码。省略该选项会生成新码，需要在 Windows 主控端更新。
- 用 `cargo test --locked -p mylink-cli --lib desktop_motion_over_tls -- --ignored --nocapture` 可检查本机 TLS 回环下的输出频率和累计位移，无需注入系统事件。

### 左侧穿屏与输入法提示

- Mac 在左侧时，Windows 主控使用 `--edge left --batch-ms 80`。穿出 Windows 左边缘后从 Mac 最右侧进入，反向从 Windows 最左侧进入。纵向位置按两块屏幕各自的可用高度等比例换算。快速斜移时取轨迹和屏幕边缘的交点，不把越界距离带到另一块屏幕。
- Mac 接收端在正常返回 Windows 前将指针移到出口并隐藏 Mac 光标（避免边缘残留光标像素），切回 Mac 或断线重置/退出时自动恢复显示。进入 Mac 后先定位并显示边缘位置，下一帧再执行同一批收到的移动。
- 在远程控制 Mac 期间，按 Windows 的 `Caps Lock`（或 `CtrlAsCmd` 预设下的 `Win + Space`）会向 macOS 发送系统原生的 `Control + Space` 快捷键，直接触发 macOS 自带的输入法切换及原生提示，不使用额外弹框。
