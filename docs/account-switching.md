# 微信账号切换指南

wx-cli 是一个本地缓存型工具：它在 `wx init` 时一次性记下"当前账号的数据库路径 + SQLCipher 密钥"，之后所有查询都基于这份缓存。一旦你切换微信账号，缓存就会和实际登录的账号脱节。这份文档说明这种脱节什么时候发生，会引发什么后果，以及怎么修复。

---

## 一、两种切号场景

| 场景 | 说明 | wx-cli 是否自动跟上？ |
|------|------|--------------------|
| **同 APP 切号** | 在同一个微信客户端里退出账号 A，登录账号 B | ❌ 不会 |
| **跨 APP 切号** | 关闭使用账号 A 的客户端，启动另一个微信客户端登录账号 B（macOS 双 container：`com.tencent.xinWeChat` / `com.tencent.xinWeChat2`） | ❌ 不会 |

> 本文假设**同时只运行一个 WeChat 进程**。`pgrep -x WeChat` 多实例时会失败回退到 mtime 启发式，可能跑偏。

---

## 二、为什么会脱节

### `wx init` 把"绑定哪个账号"刻到了配置里

`wx init` 会做三件事，全部基于**那一刻**正在跑的 WeChat 进程：

1. **检测 db_dir**：通过 `pgrep -x WeChat` 找到进程 PID，再用 `lsof -p <pid>` 找它打开的 `.../db_storage` 目录，写到 `~/.wx-cli/config.json` 的 `db_dir` 字段
2. **扫描 SQLCipher 密钥**：通过 `task_for_pid` 读那个进程的内存，把所有 32 字节密钥提取出来写到 `~/.wx-cli/all_keys.json`
3. **绑定结束**：之后 daemon 启动只会读这两个文件

切号后，那个 WeChat 进程换成了新账号：
- 新账号的 `db_storage` 在另一个目录（路径里的 wxid 段不同）
- 新账号在内存里生成的 SQLCipher 密钥**完全不同**（每次登录都是新的）

但 `~/.wx-cli/config.json` 和 `all_keys.json` **不会自动重写**。

### daemon 把配置缓存进了内存

更隐蔽：即使你手动改了配置文件，daemon **不会监听文件变化**。daemon 启动时把 db_dir + 密钥读进 `Arc<DbCache>`，之后所有查询都用这份内存副本。所以光改文件不够，还得让 daemon 重启。

---

## 三、最隐蔽的坑：切号后查询"看似正常"

切号后**老账号的 db 文件并没有被删除**，依然躺在原来的 `db_storage` 目录里。daemon 拿着老账号的密钥去解密老账号的 db，**完全能解开**，会正常返回老账号的会话/联系人/朋友圈。

所以你不会看到任何错误信息，只会看到**过时的数据**。这是最容易踩的坑——尤其是 agent 化使用时（memory-bridge 等下游程序拿到的是老账号的好友列表，但根本不知道）。

判断方法：用 `wx whoami` 命令对比 daemon 当前服务的账号 vs WeChat 进程实际登录的账号（详见第六节）。

---

## 四、`wx init` 不带 `--force` 不会重新检测

```rust
// src/cli/init.rs:13-34
if !force && config_path.exists() {
    if db_dir 路径还存在 && all_keys.json 还在 {
        println!("已初始化，数据目录: {}", db_dir);
        return Ok(());          // ← 直接返回，不重检测、不重扫密钥
    }
}
```

也就是说**单纯重跑 `wx init` 是没用的**，必须 `wx init --force` 才会真正走一遍 PID 检测 + 密钥扫描流程。

---

## 五、正确的切号 SOP

```bash
# 1. 停掉老 daemon（不停的话它内存里还缓着老配置 + 老密钥）
wx daemon stop

# 2. 重新检测 db_dir + 重扫密钥（必须 sudo，因为要 task_for_pid 读 WeChat 进程内存）
sudo wx init --force

# 3. 任意命令会自动拉起新 daemon，读新配置
wx whoami
```

也可以加个 zsh alias：

```bash
alias wx-switch='wx daemon stop && sudo wx init --force && wx whoami'
```

### 前置条件

- WeChat 进程必须正在跑（且只能有一个实例），`wx init --force` 才能通过 `pgrep -x WeChat` 找到它
- 如果 WeChat 升级或重新签名后启动，需要先按 SKILL.md 的"对 WeChat 重新签名"步骤再切号

---

## 六、检测当前是否一致：`wx whoami`

```
$ wx whoami
daemon:   wxid_gkhcxp7mp5y722  alias=datachat-daxiong  nick=小龙
process:  wxid_gkhcxp7mp5y722  (PID 45678)  ✓ matches

# 切号后但还没重 init
$ wx whoami
daemon:   wxid_gkhcxp7mp5y722  alias=datachat-daxiong  nick=小龙
process:  wangbaomi             (PID 67890)  ⚠ MISMATCH
hint:     run `sudo wx init --force` to switch wx-cli to wangbaomi
# exit code: 2
```

- daemon 行：从 `~/.wx-cli/config.json` 的 `db_dir` 路径解析 self wxid，再到 contact 表查 alias/nick
- process 行：实时跑 `pgrep -x WeChat` + `lsof`，反推出 WeChat 进程当前打开的 `db_storage` 路径里的 wxid

`--json` 输出供下游程序（如 memory-bridge）消费。退出码：

| 状态 | 退出码 |
|------|--------|
| 一致 | 0 |
| WeChat 没运行（无法判断） | 0 |
| 当前平台不支持 PID 检测（非 macOS） | 0 |
| 不一致 | 2 |

---

## 七、可选：daemon 自动失效检测（未实现）

理论上 daemon 启动时可以做一次健康检查：用记下的密钥试解 contact.db 头 16 字节，如果 HMAC 校验失败说明密钥已经过期（可能是 WeChat 重启/切号生成了新密钥），直接拒绝服务并提示用户重 init。

目前没做这个检查，因为切号场景里**老账号密钥仍然有效**（老 db 文件还在、salt 没变），健康检查也通不过来。真正稳的做法只有 `wx whoami` 这种主动对比。

---

## 八、参考

- 切号场景的隐蔽性来源：[`src/cli/init.rs:13-34`](../src/cli/init.rs)（"已初始化"快速分支）
- PID 检测路径：[`src/cli/init.rs:41-59`](../src/cli/init.rs) → [`src/config.rs:272`](../src/config.rs)（`detect_db_dir_from_pid`）
- daemon 缓存模型：[`src/daemon/mod.rs`](../src/daemon/mod.rs)（启动时一次性 load_names + cache::DbCache）
