# Jcompanion 中文上手指南

Jcompanion 让多个终端共享同一个 Eva。协调器负责记录哪个窗口可以展示角色，终端负责绘制。默认离线运行，预览和本地诊断都无需 API 密钥。

## 先试试离线剧场

如果已有生成好的 `eva-stage.html`，直接用浏览器打开。也可以在项目根目录用稳定版 Rust 生成。

```sh
cargo run --locked -p companion-host --example eva_stage > eva-stage.html
```

- **表情舞台**有纸飞机、雨中撑伞等十段表演。试试切换角色，再点“同时看 8 套皮肤”。夜行小猫的常驻动作较慢，对照会等它播完。
- **任务过程**可以查看等待审阅、失败重试、结果未知和语音插话。点时间标记可停在对应阶段。示例只使用模拟数据。
- 点击画面后用空格播放或暂停，按左右方向键逐帧查看。循环和倍速仅影响预览。开启系统减少动态效果后，画面会停止自动播放。
- **TXT** 保留当前帧的空格和换行。**PNG** 导出带背景色的角色画面。两个按钮都不会读取终端或截取桌面。

## 检查本地协调器

Linux 构建需要稳定版 Rust、C 编译器、pkg-config 和 Wayland 开发库。Debian 或 Ubuntu 上对应的软件包有 `build-essential`、`pkg-config` 和 `libwayland-dev`。在要运行 Eva 的本地图形会话中执行下列命令。自定义配置目录时，请把 `PROFILE` 换成实际路径。

```sh
cargo build --release --locked -p jcompaniond
PROFILE="${XDG_STATE_HOME:-$HOME/.local/state}/jcompanion-eva"
./target/release/jcompaniond --doctor "$PROFILE"
```

诊断只读取本地配置、文件属性和状态记录。不会创建目录、修改记忆、连接套接字、解析密钥或调用模型。返回码 1 表示检查失败或参数有误。返回码 0 时也请查看 `notes`。输出不含路径、会话标识、令牌或对话内容。

| 诊断结果 | 如何处理 |
| --- | --- |
| `profile: missing` | 首次安装可用 `mkdir -p -m 700 "$PROFILE"` 创建专用目录。升级时先核对原目录。 |
| `session: mismatch` | 回到绑定的图形会话，或按[恢复说明](recovery.md)通过受信桌面迁移。 |
| `phase: recovery_blocked` | 原窗口可能仍显示角色。让原宿主重新连接，保留 `residence.json`。 |
| `socket: path_conflict` | 自定义路径或派生的锁文件与配置目录中的文件重名。可清除两端的 `EVA_COMPANION_SOCKET` 以恢复默认路径，或在专用私有目录中选择 `eva.sock`。 |
| `socket: missing` | 尚未启动时属正常情况。启动后请核对两端环境变量。即使显示 `private`，也仅说明文件属性正常。 |
| `provider: offline` | 默认离线模式，可继续使用本地功能。 |

JWM 通常负责启动协调器。已有实例时无需重复启动。首次部署请先阅读[安装与诊断](deployment.md)。终端使用各自固定版本的宿主代码，更新协调器不会自动替换现有终端的渲染器。

## 记忆与隐私

长问句会保留开头和结尾的关键词，略过“请问”“如何”等常见提问用语。例如询问“在近期准备提交的桌面应用性能测试报告中，应该如何测量窗口渲染延迟”，结尾的“渲染延迟”仍会参与匹配。

只问一个汉字时，例如“猫？”，Eva 会查找包含该字的记忆。检索只在已获授权的范围内进行，跳过过期记忆，遵守暂停设置。客户端重复提交同一范围时，Eva 按首次出现的顺序各检索一次，避免同一条内容重复占用上下文。管理界面的字面搜索仍可搜索原词。详见[记忆规则](../crates/companion-memory/README.md)。
