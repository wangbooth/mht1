# Fork 增量变更清单

> 本文档记录 fork 仓库相对上游 `jackwener/wx-cli` 的所有功能新增和行为变更。
> 配合阅读：[踩坑记录](known-issues-fork.md)

---

## 分支策略

- `main`：原版镜像分支，只从 `origin/main` fast-forward 更新，不放 DeepMem 定制代码。
- `deepmem-main`：DeepMem 定制主分支，所有 fork 增量最终合入这里并 push 到
  `deepmem/deepmem-main`。
- `deepmem-main` 定期合入 `main`，用于吸收原版上游改动；不要 rebase 已发布的
  `deepmem-main`。

推荐同步命令：

```bash
git switch main
git pull --ff-only origin main
git switch deepmem-main
git merge main
git push deepmem deepmem-main
```

---

## 变更总览

| 特性 | 类型 | 涉及文件 |
|------|------|----------|
| PID 反查 db_dir | 改进 init 流程 | `scanner/mod.rs` `scanner/macos.rs` `config.rs` `cli/init.rs` |
| contacts 输出增加 alias 字段 | 功能增强 | `daemon/query.rs` |
| `wx whoami` 命令 | 新增命令 | `cli/whoami.rs` `cli/mod.rs` `ipc.rs` `daemon/server.rs` `daemon/query.rs` `daemon/mod.rs` `config.rs` |
| `wx init --force` 自动停老 daemon | 行为变更 | `cli/init.rs` `cli/daemon_cmd.rs` |
| `wx has-changes` 命令 | 新增命令 | `cli/has_changes.rs` `cli/mod.rs` `ipc.rs` `daemon/server.rs` `daemon/cache.rs` |

---

## 1. PID 反查 db_dir（替代 mtime 启发式）

**上游行为**：`wx init` 用 mtime 启发式在 `~/Library/Containers/com.tencent.xinWeChat*/` 下找最近修改的 `db_storage` 目录。双开场景下容易跑偏到错误的账号。

**fork 改动**：优先通过 `pgrep -x WeChat` 找到进程 PID，然后 `lsof -p <pid> -F n` 找这个进程实际打开的 `db_storage` 路径。lsof 失败时回退到上游的 mtime 启发式。

### 变更文件

**`src/scanner/mod.rs`** — 新增 pub 函数 `find_wechat_pid()`，统一跨平台入口：macOS 走 `pgrep`，Linux/Windows 分别委托各自平台模块（目前返回 None）。

**`src/scanner/macos.rs`** — 内部 `find_wechat_pid()` 可见性从 `fn` 改为 `pub(super) fn`，供 `scanner/mod.rs` 调用。

**`src/config.rs`** — 新增 `detect_db_dir_from_pid(pid: u32) -> Option<PathBuf>`：解析 lsof 输出，正则匹配 `/db_storage/` 路径。macOS only，非 macOS 返回 None。

**`src/cli/init.rs:41-59`** — init 流程改为先尝试 PID 反查，失败再回退 mtime。

---

## 2. contacts 输出增加 alias（微信号）字段

**上游行为**：`wx contacts` 只输出 `username`（wxid）和 `display`（备注名 > 昵称 > wxid 的优先级）。

**fork 改动**：新增 `alias` 字段。`alias` 是用户自设的微信号短号，未设置时输出 null。`--query` 过滤也支持按 alias 匹配。

### 变更文件

**`src/daemon/query.rs`**

- `Names` 结构体新增 `aliases: HashMap<String, String>` 字段
- `load_names()` SQL 从 4 列改为 5 列：`SELECT username, nick_name, remark, verify_flag, alias FROM contact`
- `q_contacts()` 输出增加 `alias` 字段（null 表示未设置），`--query` 过滤条件增加 alias 匹配

---

## 3. `wx whoami` 命令

**上游**：不存在此命令。

**fork 新增**：显示并对比两个独立的"当前账号"概念，用于检测切号后配置是否过时。

```
$ wx whoami
daemon:   wxid_gkhcxp7mp5y722  alias=datachat-daxiong  display=小龙
process:  wxid_gkhcxp7mp5y722  (PID 45678)  ✓ matched
```

### 设计

- **daemon 侧**：通过 IPC 调 daemon 拿 `config.json` 里的 `db_dir` 路径解析出的 wxid，再反查 contact 表拿 alias 和 display name
- **process 侧**：本地直接跑 `pgrep + lsof`，实时反推当前 WeChat 进程对应的 wxid
- **对比**：两者一致退出码 0，不一致退出码 2（方便脚本检测），WeChat 未运行时视为无法判断（退出码 0）

### 变更文件

**`src/cli/whoami.rs`**（新文件）— 完整的 CLI 命令实现。`ProcessAccount` 枚举覆盖 `Found / NotRunning / DetectionUnsupported / DetectionFailed` 四种状态。

**`src/cli/mod.rs`** — 注册 `Whoami { json: bool }` 子命令 + dispatch。

**`src/ipc.rs`** — `Request` 枚举新增 `Whoami` 变体。

**`src/daemon/server.rs`** — dispatch 增加 `Whoami` 分支，路由到 `query::q_whoami()`。

**`src/daemon/query.rs`** — 新增 `q_whoami()` 函数；`Names` 结构体新增 `self_username: Option<String>` 和 `db_dir: PathBuf` 字段。

**`src/daemon/mod.rs`** — daemon 启动时填充 `names.self_username`（调 `config::extract_wxid_from_db_dir`）和 `names.db_dir`。

**`src/config.rs`** — 新增 `extract_wxid_from_db_dir()` + 内部 `strip_hex4_suffix()` + 7 个单元测试。处理 WeChat 4.x 账号目录名的 `_<4位hex>` 后缀剥离。

---

## 4. `wx init --force` 自动停老 daemon

**上游行为**：`wx init --force` 写完新配置就结束。daemon 内存里缓的还是老配置/老密钥，必须手动 `wx daemon stop` 才能让新配置生效。切号后容易出现 `wx whoami` 显示 daemon vs process 不一致。

**fork 改动**：`cmd_init` 在写完新配置后自动调用 `stop_daemon_silently()`。下一条 `wx` 命令会自动拉起新 daemon 读新配置，整个切号 SOP 从三步缩减为两步。

### 变更文件

**`src/cli/daemon_cmd.rs`** — 新增 pub 函数 `stop_daemon_silently()`。与 `cmd_stop()` 的区别：daemon 未运行时静默返回；kill 失败只 warn 不 error；输出走 stderr 保持 init 主输出干净。

**`src/cli/init.rs:118`** — 在写完 config.json 后调用 `super::daemon_cmd::stop_daemon_silently()`。

---

## 5. `wx has-changes` 命令（准实时同步支持）

**上游**：不存在此命令。

**fork 新增**：轻量 stat-only 查询，供 memory-bridge 高频轮询（每 3s）检测 WeChat 数据库变化。不触发解密，开销为几微秒级别的 stat 系统调用。

```
$ wx has-changes --json
{"changed": true, "session_mtime": 1715180123456789000}

$ wx has-changes --json --since 1715180123456789000
{"changed": false, "session_mtime": 1715180123456789000}
```

### 设计

- **`HasChanges` IPC 请求**：客户端传入上次 `session_mtime`（纳秒精度 unix epoch），daemon 做两次 stat（`session.db` + `session.db-wal`），比较 max mtime 判断是否有变化
- **`DbCache::session_mtime()` 方法**：直接 stat 文件，不走 `DbCache::get()`（不触发解密），安全用于高频调用
- **首次调用**（不传 `--since`）：必定返回 `changed: true`
- **文件不存在时**：`mtime_nanos()` 返回 0，等效于无变化

### 变更文件

**`src/ipc.rs`** — `Request` 枚举新增 `HasChanges { last_session_mtime: Option<u64> }` 变体。

**`src/daemon/cache.rs`** — `DbCache` impl 新增 `pub fn session_mtime(&self) -> u64` 方法。

**`src/daemon/server.rs`** — `dispatch()` 新增 `HasChanges` match arm，返回 `{changed, session_mtime}`。

**`src/cli/has_changes.rs`**（新文件）— CLI 命令实现，接受 `--since` 和 `--json` 参数。

**`src/cli/mod.rs`** — 注册 `HasChanges { since: Option<u64>, json: bool }` 子命令 + dispatch。

---

## 6. 文档

**`docs/known-issues-fork.md`**（新文件）— fork 专有的踩坑记录，涵盖：
- 切换账号后 daemon 配置脱节的机制和 SOP
- macOS codesign 重签名三种失败模式及修复方案
- 双开 PID 检测失败、daemon 不监听配置变化等其他已知问题
- 代码定位索引表

**`docs/fork-changes.md`**（本文件）— 变更清单。
