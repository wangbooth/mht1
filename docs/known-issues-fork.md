# wx-cli 使用踩坑记录（fork 增量）

> 本文件是 fork 仓库的专有文档，**上游 jackwener/wx-cli 没有同名文件**。
> 跟上游 merge 时这个文件不会冲突，所有 fork 私货的避坑内容都集中在此处。
> 上游已有的 README.md / SKILL.md / docs/macos-3x-vs-4x-decryption-guide.md 不在本文记录范围。

---

## 一、切换微信账号 / 切换微信 APP

### 1.1 两种切号场景

| 场景 | 说明 | wx-cli 是否自动跟上？ |
|------|------|--------------------|
| **同 APP 切号** | 在同一个微信客户端里退出账号 A，登录账号 B | ❌ 不会 |
| **跨 APP 切号** | 关闭使用账号 A 的客户端，启动另一个客户端登录账号 B<br>（macOS 双 container：`com.tencent.xinWeChat` / `com.tencent.xinWeChat2`） | ❌ 不会 |

> **前提约束**：本文假设同时只运行一个 WeChat 进程。`pgrep -x WeChat` 多实例时输出多行会 parse 失败，PID 检测会回退到 mtime 启发式，可能跑偏到错误的账号目录。

### 1.2 为什么会脱节

`wx init` 把"绑定哪个账号"刻到了配置里，并且基于**那一刻**正在跑的 WeChat 进程：

1. **检测 db_dir**：`pgrep -x WeChat` 找进程 PID + `lsof` 找它打开的 `.../db_storage` 目录，写到 `~/.wx-cli/config.json`
2. **扫描密钥**：`task_for_pid` 读那个进程内存，把所有 SQLCipher 密钥写到 `~/.wx-cli/all_keys.json`
3. **绑定结束**：之后 daemon 启动只读这两个文件

切号后那个 WeChat 进程换成了新账号，新账号的 db_storage 在另一个目录，新账号在内存里生成的 SQLCipher 密钥也完全不同。但 `~/.wx-cli/config.json` 和 `all_keys.json` **不会自动重写**。

更隐蔽的是 daemon **不监听文件变化**：启动时把 db_dir + 密钥读进 `Arc<DbCache>`，之后所有查询都用这份内存副本。光改文件不够，还得重启 daemon。

### 1.3 最隐蔽的坑：切号后查询"看似正常"

切号后**老账号的 db 文件没被删除**，依然躺在原来的 `db_storage` 目录里。daemon 用老密钥解老 db，**完全能解开**，会正常返回老账号的会话/联系人/朋友圈。

所以你不会看到任何错误，只会看到**过时的数据**。这是最容易踩的坑——尤其 agent 化使用时（memory-bridge 这类下游程序拿到的是老账号的好友列表，但根本不知道）。

判断方法：用 `wx whoami` 命令对比 daemon 当前服务的账号 vs WeChat 进程实际登录的账号。

### 1.4 `wx init` 不带 `--force` 不会重新检测

```rust
// src/cli/init.rs:13-34
if !force && config_path.exists() {
    if db_dir 路径还存在 && all_keys.json 还在 {
        println!("已初始化，数据目录: {}", db_dir);
        return Ok(());          // ← 直接返回，不重检测、不重扫密钥
    }
}
```

**单纯重跑 `wx init` 没用**，必须 `wx init --force` 才会真正走一遍 PID 检测 + 密钥扫描。

### 1.5 正确的切号 SOP（两步）

```bash
# 1. 重新检测 db_dir + 重扫密钥（必须 sudo，因为要 task_for_pid 读 WeChat 进程内存）
#    fork 增量：写完新配置后会自动 stop 老 daemon，无需手动 wx daemon stop
sudo wx init --force

# 2. 任意命令会自动拉起新 daemon，读新配置
wx whoami
```

> **fork 增量**：上游版本里 `wx init --force` 不会自动 stop daemon，需要手动 `wx daemon stop` 三步走。本 fork 在 `cmd_init` 写完新配置后调用 `daemon_cmd::stop_daemon_silently()`，把这一步内化（参见 `src/cli/init.rs` + `src/cli/daemon_cmd.rs::stop_daemon_silently`）。

### 1.6 用 `wx whoami` 检测一致性

`wx whoami` 同时显示并对比两个独立的"当前账号"概念：

```
$ wx whoami
daemon:   wxid_gkhcxp7mp5y722  alias=datachat-daxiong  display=小龙
process:  wxid_gkhcxp7mp5y722  (PID 45678)  ✓ matched

# 切号后但还没重 init
$ wx whoami
daemon:   wxid_gkhcxp7mp5y722  ...
process:  wangbaomi             ⚠ MISMATCH
# exit code: 2
```

退出码：

| 状态 | 退出码 |
|------|--------|
| 一致 | 0 |
| WeChat 没运行（无法判断） | 0 |
| 当前平台不支持 PID 检测（非 macOS） | 0 |
| 不一致 | 2 |

`--json` 输出供下游程序消费。

---

## 二、macOS codesign 重签名失败

### 2.1 为什么必须重签

WeChat 4.x 由腾讯用 Developer ID 签发，并启用了 **hardened runtime**：

```
$ codesign -dv /Applications/WeChat.app
Authority=Developer ID Application: Tencent Mobile International Limited (5A4RE8SF68)
flags=0x10000(runtime)        ← hardened runtime
```

hardened runtime 默认**禁止其他进程读它内存**。wx-cli 必须用 `task_for_pid` 读 WeChat 内存才能扫密钥，所以**必须把 hardened runtime flag 清掉**——做法是 ad-hoc 重签：

```bash
codesign --force --deep --sign - /Applications/WeChat.app
```

ad-hoc 签名（用 `-` 作为 identity）不带 `runtime` flag，重签后：

```
$ codesign -dv /Applications/WeChat.app
flags=0x2(adhoc)              ← 没有 runtime 了
```

### 2.2 失败模式 ①：`signature in use` 或子组件损坏

某些 dylib 的签名挂坏了，重签时报错。SKILL.md 有提到 `librtp_mpeg4_plugin.dylib` 这条具体修法，但**实际报错的 dylib 因 WeChat 版本不同而异**。通用诊断：

```bash
# 看到底是哪个文件签名坏了
codesign --verify --verbose=4 /Applications/WeChat.app 2>&1 | grep -E "invalid|not signed"
```

修法：报错指出的文件先 `--remove-signature`，再整体 `--force --deep --sign -`：

```bash
codesign --remove-signature "<报错路径>"
codesign --force --deep --sign - /Applications/WeChat.app
```

### 2.3 失败模式 ②：`Operation not permitted`（最坑）

报错样例：

```
$ sudo codesign --force --deep --sign - /Applications/WeChat.app
/Applications/WeChat.app: replacing existing signature
/Applications/WeChat.app: Operation not permitted
In subcomponent: /Applications/WeChat.app/Contents/MacOS/WeChatAppEx.app
```

**根因不是签名本身，是 macOS 的 TCC + App Management 保护**：

- **TCC 标记**：你以前给 WeChat 授权过完整磁盘访问 / 屏幕录制 / 通讯录 等系统权限，TCC 会在 bundle 上打 `com.apple.macl` 这个 xattr 标记
- **App Management 保护**（macOS 14 Sonoma+）：系统默认禁止 App 修改 `/Applications/` 里其他 App 的 bundle 内容
- 这两层保护**对 sudo / root 都生效**——不是文件权限问题，是内核拦截

诊断命令：

```bash
xattr -l /Applications/WeChat.app
# 看到 com.apple.macl 就说明 TCC 加过保护
```

#### 修复方案 A：直接删 xattr（最快，常常被 TCC 阻止）

```bash
sudo xattr -d com.apple.macl /Applications/WeChat.app
sudo codesign --force --deep --sign - /Applications/WeChat.app
```

如果第一步报 `Operation not permitted`，xattr 被 TCC 锁住，跳到方案 B 或 C。

#### 修复方案 B：复制到 `/tmp` 签好再放回（最稳，会丢 TCC 授权）

```bash
sudo cp -R /Applications/WeChat.app /tmp/WeChat.app
sudo codesign --force --deep --sign - /tmp/WeChat.app

# 验证
codesign -dv /tmp/WeChat.app 2>&1 | grep -E "flags|Authority"
# 期望：flags=0x2(adhoc)，无 Authority 行

# 替换原位置
sudo rm -rf /Applications/WeChat.app
sudo mv /tmp/WeChat.app /Applications/WeChat.app
```

**代价**：重新打开 WeChat 时，系统会重新询问完整磁盘访问、屏幕录制等所有系统权限，要再点一遍授权。

#### 修复方案 C：给 Terminal 加 App Management 权限（macOS 14+ 推荐）

> ✅ **本机踩坑实测：方案 C 直接成功**

适用于 macOS Sonoma (14.x) 或更新版本：

1. 打开 `System Settings`（系统设置）
2. 进入 `Privacy & Security` → `App Management`
3. 把当前的 Terminal（或 iTerm2 / WezTerm 等）添加进去并打开开关
4. 完全关闭并重启那个 Terminal（让权限生效）
5. 重新跑 `sudo codesign --force --deep --sign - /Applications/WeChat.app`

这是最干净的方案——不丢 TCC 授权、不需要重新对 WeChat 授权、操作只发生在系统设置层。

### 2.4 签完之后的验证

```bash
codesign -dv /Applications/WeChat.app 2>&1 | grep -E "flags|Authority"
```

期望输出：
- `flags=0x2(adhoc)` ✓
- 没有 `Authority=Developer ID Application` 行 ✓

如果还看到 `flags=0x10000(runtime)`，说明 ad-hoc 签名没成功，hardened runtime 还在。

---

## 三、其他踩过的坑

### 3.1 WeChat 必须先 quit 才能重签

`codesign` 不能改一个正在运行的 bundle，会报 `signature in use` 或 `Resource fork ... not allowed`。所以重签前必须：

```bash
killall WeChat
sleep 1
ps -ef | grep -i wechat | grep -v grep   # 确认没残留进程
```

### 3.2 双开场景下 PID 检测失败

`scanner::find_wechat_pid` 用 `pgrep -x WeChat`：

```rust
// src/scanner/macos.rs:80-92
fn find_wechat_pid() -> Option<libc::pid_t> {
    let output = std::process::Command::new("pgrep")
        .args(["-x", "WeChat"])
        .output().ok()?;
    if !output.status.success() { return None; }
    let s = String::from_utf8_lossy(&output.stdout);
    s.trim().parse().ok()        // ← 多行字符串 parse 成 i32 失败 → None
}
```

如果同时跑了 `WeChat.app` 和 `WeChat2.app` 两个实例，pgrep 会输出两行 PID，`s.trim().parse()` 直接失败返回 None。`wx init` 会回退到 mtime 启发式，可能跑偏到错误的账号目录。

**应对**：使用 wx-cli 期间，确保**只有一个 WeChat 进程在跑**。这也是 1.1 节那个前提约束的来源。

### 3.3 daemon 不监听配置文件变化

daemon 启动时一次性把 `~/.wx-cli/config.json` + `~/.wx-cli/all_keys.json` 读进 `Arc<DbCache>`，之后**不会重读**。手动改了文件、或者跑了 `wx init --force` 写了新文件，daemon 还在用老的内存副本。

**应对**：
- 通过 `wx init --force` 换配置：本 fork 已经在 init 末尾自动 stop daemon（§1.5），无需手动操作
- 手动编辑 `~/.wx-cli/config.json` 等场景：必须 `wx daemon stop`，下次任意 `wx` 命令会自动拉起新 daemon 读新配置

### 3.4 daemon 自动失效检测：未实现

理论上 daemon 启动时可以做一次健康检查（用记下的密钥试解 contact.db 头 16 字节，HMAC 校验失败说明密钥过期）。

目前**没做这个检查**，因为切号场景里**老账号密钥仍然有效**（老 db 文件还在、salt 没变），健康检查也通不过来。真正稳的做法只有 `wx whoami` 这种主动对比。

---

## 附录：参考代码定位

| 关注点 | 代码位置 |
|--------|----------|
| `wx init` 不带 `--force` 跳过重检测 | `src/cli/init.rs:13-34` |
| PID 检测优先于 mtime | `src/cli/init.rs:41-59` |
| lsof 反查 db_storage | `src/config.rs::detect_db_dir_from_pid` |
| 路径反推 wxid | `src/config.rs::extract_wxid_from_db_dir` |
| daemon 配置加载（一次性） | `src/daemon/mod.rs::async_run` |
| daemon Names 缓存模型 | `src/daemon/query.rs::Names` |
| `wx whoami` 实现 | `src/cli/whoami.rs` |
| 单 WeChat 进程约束 | `src/scanner/macos.rs::find_wechat_pid` |
