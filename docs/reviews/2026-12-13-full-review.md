# HGhub 全功能审查报告

审查对象：`https://github.com/Minereel/HGhub`（commit `0f034d2`，浅克隆于 本仓库）
审查方式：逐文件通读全部 Rust/Kotlin/TS 源码 + 协议文档 + 测试，静态分析；本机可跑的自动化门禁已实跑。
审查日期：2026-12-13

---

## 一、结论速览

| 维度 | 结论 |
|---|---|
| 架构质量 | **高**。宿主/插件边界清晰：独立线程 + 独立 QuickJS runtime + 64 MiB 堆 + 1 秒同步切片中断；插件无法触达原生桥函数 |
| 安全 | **高**。SSRF 双层策略、按跳校验、DNS 固定、凭据不跨 origin、能力白名单、媒体资源不可猜、登录 WebView 独立进程与独立 profile |
| 功能完整度 | **高**。README 承诺的 6 组能力全部有真实接线（非空壳），另有 24 个主题 98 个测试 |
| 主要问题 | 集中在**错误恢复与并发边界**：索引单条损坏会让全部插件加载失败；`interrupted` 标志不复位导致错误误报与跳过 `dispose`；更新回滚快照语义偏移；GET 合并键不含 Cookie 罐版本。无远程可利用的严重漏洞 |
| 严重度分布 | 高 1 / 中 4 / 低 7 / 文档不一致 2 / 已知缺口 4 |

**一句话**：这是一份工程质量明显高于同类项目的代码；它的问题不在"安全设计"，而在"坏数据/坏网络之后的恢复行为"。

---

## 二、我实跑的自动化门禁

| 门禁 | 结果 |
|---|---|
| `node scripts/test-unit.mjs` | **6/6 通过**（back / metadata-cache / playback-selection / plugin-order / version-compare / watch-status） |
| `npx tsc --noEmit` | **0 错误** |
| `node scripts/build-docs.mjs` + `test-docs.mjs` | **20 页、595 本地链接、120 归档链接、19 个 SKILL 文件全通过**，安装页含"覆盖被拒绝"用例 |
| `cargo test`（hpp） | **无法在本机运行**：`vendor/rquickjs-sys/build.rs:220` 要求 `NDK_HOME`/`ANDROID_NDK_HOME`，本机无 Android NDK（`rquickjs-sys` 是为 Android 目标交叉编译 QuickJS）。这是**环境限制，不是仓库缺陷**；在带 NDK 的 CI 上应可运行 |

> 说明：本机（Android，无 NDK）无法编译 Rust 测试，因此"测试是否全部通过"我只能核对其**覆盖点**，不能确认执行结果。

---

## 三、发现清单（按严重度）

### 🔴 高

**H1. 索引中任一条目元信息损坏 → 应用加载时全部插件失效**
`src-tauri/crates/hpp/src/manager.rs:121`
`PluginManager::with_mode` 在遍历索引时直接 `Meta::parse(...)?`，一条解析失败就把整个 `with_mode` 变成 `Err`。`installed()`（:234 起）里 `Network::new`/`Store::open`/`load` 也用 `?`。
- 触发场景：索引文件半写（断电）、磁盘位翻转、或未来版本把某字段改成新类型后回退旧版运行 → **打开应用时所有插件都不可用**，用户看到的是空片库，且没有"跳过坏条目继续加载"的降级。
- 建议：逐条 `match`，坏条目记入日志并跳过（或在 UI 标红），不要中断整体加载。

### 🟠 中

**M1. `interrupted` 标志一旦置位，在 Engine 生命周期内不会复位 → 错误被误报为超时、`dispose` 被跳过**
`src-tauri/crates/hpp/src/runtime.rs:80,170,351`
- 中断线程在"单次同步切片超过 1 秒 / 初始化超时 / 插件被取消 / 关闭"时置 `interrupted=true`，但 `invoke()`（:313）只重置 `slice`、**不重置 `interrupted`**。
- 后果：一旦发生过一次切片超时，`error()`（:170-172）会把该 Engine 之后抛出的**任何**异常都包装成 `timeout`；`Drop`（:351）也会因 `interrupted` 为真而**跳过插件 `dispose` 通知**（插件失去清理机会，例如释放媒体会话）。
- 缓解：worker 空闲会被驱逐（`MAX_ACTIVE_WORKERS`），新 Engine 的 `interrupted` 为 false；所以在"持续使用、不空闲"的情况下问题最明显。
- 建议：每次 `call` 开始时把 `interrupted` 复位；`error()` 依据本次切片是否超时判断，而不是依赖累积标志。

**M2. 更新回滚快照语义偏移（`plugin.previous.json` 在写新代码前被覆盖）**
`src-tauri/crates/hpp/src/manager.rs` install_code 路径（约 :927）
写新 `plugin.js` 之前先把 `plugin.previous.json` 覆盖成"当前旧版"；若随后索引保存失败走回滚，旧 `plugin.js` 恢复了，但 previous 指针指向的是**更早的版本**。
- 触发场景：更新过程中断电/磁盘满 → 用户点"恢复上一版本"会退两代。
- 建议：先写新版本成功、再更新 previous 指针（或把 previous 与 plugin.js 一起原子替换）。

**M3. 匿名/带 Cookie 的 GET 合并键不含 cookie 罐内容版本**
`src-tauri/crates/hpp/src/network/api.rs:272-286`、`network.rs:297-316`
- 合并键只含 `cookies`（布尔）与网页登录会话 `generation`，**不含普通 Cookie 罐的内容版本**。
- 触发场景：插件先 `hg.cookies.set` 写入新 Cookie，立刻对同一 URL 发等价 GET；若前一次请求的 flight 尚未结束，新请求会 join 旧 flight，拿到的是**用旧 Cookie 集取回的结果**（身份过期或串号）。
- 契约层面："带 Cookie 不合并"按实现只看**显式 Cookie 头**；默认 `credentials: "include"` 时仍会合并，因此与文档 03:63 的字面表述存在差距。
- 建议：键里加入 Cookie 罐版本号（每次 `cookies.set/clear`、每次收到 `Set-Cookie` 递增），或在有 Cookie 时禁用合并。

**M4. 详情数据就地刷新后，点赞/收藏按钮不随之同步**
`src/plugins/MediaInteractions.tsx:10-11、16-23`
- `liked/favorite` 用 `useState(detail.interaction?.liked)` 初始化；同步 state 的 `useEffect` 只监听 `plugin.meta.id`、`detail.id`、`kind` 的**认证成功**回调，不监听 `detail.interaction` 的变化。
- 触发场景：同一媒体页内刷新详情或换源后重新拉取详情（`PluginMediaDetail.tsx` 就地 `setDetail`，组件不重挂载）且服务端 `interaction` 已变化 → 按钮显示旧状态，下一次点按可能方向相反。
- 说明：登录成功路径**会**重新拉取并同步状态，这一条只覆盖"非登录触发的详情重载"。
- 建议：加一个 `useEffect` 在 `detail.interaction` 变化时同步 state。

> **撤销项（复核后不成立）**
> - ~~`hg.http` 缓存 TTL 上限文档 7 天、实现 1 天~~：我看串了字段。文档 04:109 写的是 `ttlSec` 上限 **86400**、`staleIfErrorSec` 上限 **604800**（7 天）；`network.rs:461-467` 的 `clamp(0.0, 86400.0)` 与 `clamp(0.0, 604800.0)` 与文档**完全一致**。
> - ~~重定向把 POST body 重放到新地址~~：`network.rs:647` `let follow = body.is_none() && v["redirect"] != "manual";` 有请求体时强制不跟随，与文档 04:94 一致，**不存在重复提交**。
> - ~~代理模式下 DNS 豁免可绕过内网校验~~：严格解析发生在登记活跃源之前，豁免只覆盖 OS 配置的代理主机名（见第七节附录）。

### 🟡 低

**L1. `plugin.previous` 之外的删除顺序**
`manager.rs:1041` `remove()` 先 `save()` 再 `remove_dir_all`；删目录失败时索引已无该插件、目录残留。残留会被下次加载忽略，危害小。

**L2. `resource()` 潜在 panic**
`media.rs:322` 在 `kind == "subtitle"` 时对 `stream["format"]` 直接 `unwrap()`。当前无 subtitle 资源注册点（字幕走播放流的 `subtitles`，已由 model 校验），属**潜在**（未来若加调用点即触发）。

**L3. 媒体服务无 Host/Origin 校验且 CORS 为 `*`**
`media.rs:800-806`。服务绑回环、资源名 32 字节随机、需会话 ID、无凭据，实际风险低；但若同机有恶意页面，理论上可探测已知 URL 的媒体内容。建议加 `Sec-Fetch-Site` 或 Origin 白名单。

**L4. `debug_log` 无大小上限/轮转**
`src-tauri/src/logging.rs`。仅由 `main.tsx` 全局错误钩子调用，非插件可达；长期使用日志会持续增长。建议加 5 MB 上限。

**L5. 注册了 `tauri-plugin-fs`/`tauri-plugin-dialog` 但未授予任何 capability**
`src-tauri/src/lib.rs` 注册了这两个插件，`capabilities/default.json` 只给 `core:*`。前端不使用它们，`pick_plugin_files` 走的是 `app.dialog()`（也受 capability 约束）。属权限面冗余，建议移除未用插件。

**L6. 429/503 冷却表只增不减**
`src-tauri/crates/hpp/src/network/api.rs:151-154`、`network.rs:70`。`cooldown` 是全局 `Arc<Mutex<HashMap<String, Instant>>>`，条目从不清理。跨插件共享是**设计意图**（有测试 `cooldown_is_shared_across_plugins_...` 断言），但表项只增不减；长期运行下条目数约等于"曾收到 429 的不同主机数"，增长缓慢、单条约百字节，实害很小。建议插入时顺手清理已过期项。

**L7. 限速轮询占用并发许可，可能同主机队头阻塞**
`src-tauri/crates/hpp/src/network/api.rs:117-124`。`send()` 先取"每主机 ≤4 / 每插件 6"的许可，再调 `rate_limit()` 轮询令牌（每 50 ms 一次）。令牌不足时，最多 6 个请求会各自**占着主机许可空转**，同主机其他请求被排在后面。
- 触发场景：插件持续以高于 5 次/秒的节奏打同一主机，实际吞吐会低于理论值。
- 建议：先 `rate_limit()` 再取许可，或令牌不足时先释放许可再睡。

> **代码一致性小项（不构成缺陷）**：`buffered()` 每跳 `set_fragment(None)`（`network/api.rs:205`），而流式 `request()`（`network.rs:428`）没有；两者对 fragment 的处理不一致，但因 3xx 响应不携带 fragment 到下一请求，实际无影响。

> **存疑待真机验证**：`pick_plugin_files` 在 Android 上使用 `blocking_pick_files`（`src-tauri/src/plugins.rs`）。Tauri 官方文档指出 blocking 对话框 API 在移动端不受支持，而前端在 Android 上仍显示"选择插件文件"按钮（只对"选择目录"做了 Android 专用路径）。建议在 Android 真机点一次确认。

### 📄 文档与实现不一致（2 条）

| 位置 | 文档 | 实现 |
|---|---|---|
| `hg.env.protocol` / `app.version` | 示例 `"1.0.0"` | 写死 `"1.0.0-dev"` / `"0.0.1"`（`prelude.js:204`） |
| `EXT-X-BYTERANGE` | 09 章称"应保留并支持" | `IMPLEMENTATION.md` 已声明"不支持、UNSUPPORTED"（属**已知缺口**而非隐藏缺陷，但两文档口径应统一） |

> 缓存 TTL 曾被我误报为"文档 7 天 / 实现 1 天"，复核后**不成立**：文档 04:109 的 `ttlSec` 上限就是 86400，7 天是 `staleIfErrorSec` 的上限，实现两者都与文档一致（见第三节撤销项）。

---

## 四、功能覆盖清单（逐项核对真实接线）

### 插件运行时（Rust `hpp` crate）
| 功能 | 状态 | 证据 |
|---|---|---|
| 独立 runtime / 线程 / 64 MiB 堆 | ✅ 完整 | `runtime.rs` Engine::new |
| 1 秒同步切片中断 | ✅ | `runtime.rs:80,202` |
| 调用归属（Promise 钩子） | ✅（见 M1） | `runtime.rs:127-150` |
| 8 在途 / 32 排队 | ✅ | `runtime.rs` 常量 |
| 能力门禁（方法白名单） | ✅ | `manager.rs:1079` |
| 日志脱敏与上限 | ✅ | `native.rs` logs |
| `hg.storage` 5 MiB/TTL/二进制 | ✅ | `store.rs:82` |
| `hg.crypto`（digest/hmac/aes/rsa/random） | ✅ | `native.rs` 且 `rsa_crypto.rs` 有测试 |
| `hg.codec`（base64/hex/utf8/decodeText） | ✅ | `native.rs` |
| `hg.html`（parse/select/node 句柄） | ✅ | `native.rs` docs/nodes map + `clear(scope)` |
| `hg.url`（whatwg 语义） | ✅ | `runtime_contract.rs` 3 个测试 |
| `hg.settings` / `hg.endpoint.url` | ✅ | `manager.rs:290` |

### 网络与登录
| 功能 | 状态 | 证据 |
|---|---|---|
| SSRF 双层策略 | ✅ | `network_policy.rs:83-260` |
| 严格模式开关与作用范围 | ✅（明示放宽） | `network_policy.rs` + 文档 03:41 |
| 每跳重定向校验 | ✅ | `network.rs` fetch_once |
| DNS 固定 / FakeIP 放行 | ✅ | `network_policy.rs` |
| 令牌桶 5/秒、上限 15 | ✅ | `network.rs:382` |
| 每插件并发 6 / 每主机 4 | ✅ | Semaphore |
| 匿名 GET 合并（含键约束） | ✅ | `network/api.rs` buffered |
| Cookie jar / 作用域 / 跨 origin 不转交 | ✅ | `network.rs:297-380` |
| 响应缓存（no-store/Vary/Set-Cookie） | ✅（TTL 上限见 M3） | `network.rs:500` |
| 网页登录（独立进程/profile/origin 限定） | ✅ | `android/LoginWebViewActivity.kt` + `LoginProfileIsolationTest.kt` |
| `webview.open` 抑制与单窗口 | ✅ | `runtime.rs:795` |

### 媒体传输与播放
| 功能 | 状态 | 证据 |
|---|---|---|
| 会话/资源 UUID 与上限 | ✅ | `media.rs:377-396` |
| HLS 改写（保留查询串/密钥/map） | ✅ | `media.rs` rewrite + `transport.rs:hls_redirect_*` |
| Range/HEAD/206/416 | ✅ | `media.rs:1160` + `transport.rs:progressive_range_head_and_release` |
| 预取双轨预算/单飞/退避 | ✅ | `media/prefetch.rs` |
| 换源原子替换与会话取消 | ✅ | `transport.rs:shared_refresh_switches_resources_atomically_*` |
| 字幕（SRT/VTT）隔离失败 | ✅ | `transport.rs:srt_tracks_use_declared_format_and_isolate_failures` |
| 外部流机制（INTERACTION_REQUIRED） | ✅ | `media.rs` |
| 解密资源（AES） | ✅ | `media.rs:1068` |
| `EXT-X-BYTERANGE` | ❌ 已知缺口 | IMPLEMENTATION 明示 |

### 分发 / 安装 / 更新
| 功能 | 状态 | 证据 |
|---|---|---|
| 导入预览 + 15 分钟令牌 | ✅ | `distribution.rs:431-541` |
| 修订号（revision）改写拒绝 | ✅ UUID 精确比较 | `manager.rs:845-940` |
| 更新版本比较 / base_hash 防误装 | ✅ | `updater.rs` |
| 失败恢复上一可用版本 | ⚠️（见 M2） | `distribution.rs:843` |
| 自动更新策略 / 播放门禁 | ✅ | `updater.rs:330+` |
| 表单 auth/ui 全流程 | ✅ | `forms.rs` + `forms.rs` 测试 6 个 |
| 片库（收藏/追更/历史/进度） | ✅ | `library.rs` 原子落盘 + `content_library.rs` 8 个测试 |
| 线路 endpoints / 解析器偏好 | ✅ | `endpoints.rs`、`resolver_preferences.rs` 各有测试 |

### 前端
| 功能 | 状态 | 证据 |
|---|---|---|
| 播放/切集/线路/解析器/续播 | ✅ | `ContentPlayer.tsx`、`PluginMediaDetail.tsx` |
| 手势（竖滑/横滑/长按/双击/捏合） | ✅ | `Feed.tsx:360-560` |
| 键盘/无障碍/PiP/全屏/播放锁 | ✅ | `PlayerControls.tsx`、`Feed.tsx:225` |
| 聚合搜索/分类/推荐/信息流 | ✅ | `BrowsePages.tsx`、`FeedPage.tsx` |
| 直播/图文/评论/互动 | ✅ | `LivePage`、`ArticlePage`、`CommentsPanel`、`MediaInteractions`（状态同步见 M4） |
| 云端片库/分页/去重 | ✅ | `CloudLibrary.tsx` |
| 插件导入/更新/分发界面 | ✅（Android 选文件按钮存疑） | `PluginDistribution.tsx` |
| 应用自更新（仅跳转释放页，不自动装） | ✅ | `src/appUpdates.ts` |

### Android 原生
| 功能 | 状态 | 证据 |
|---|---|---|
| 登录独立进程 | ✅ | `ProcessIsolationFixture.kt` + `ProcessLoginIsolationTest.kt` |
| 每次新 WebView profile | ✅ | `LoginWebViewProfile.kt` |
| 分区 Cookie 读取（主页 origin） | ✅ | `LoginWebViewActivity.kt` |
| 文档选择器路径校验（禁绝对/编码分隔符） | ✅ | `PluginDocumentPaths.kt` |
| cleartext 仅 127.0.0.1 | ✅ | `network_security_config.xml` |
| 安全区内缩 | ✅ | `MainActivity.kt` |

---

## 五、已验证的"设计亮点"（不是空话，有代码位置）

1. **插件绝对拿不到原生桥**：`__hppSync/__hppSend/__hppFinish` 在 prelude 求值后从全局删除，`syncNative` 被闭包捕获；插件模块作用域里没有 `api` 对象。
2. **按跳合并键**：请求合并键包含代理代际、严格模式、每跳地址、头、Cookie 策略、重定向模式、响应上限——不会把不同安全语义的请求并成一次。
3. **媒体 URL 不可猜**：前端只拿到 `/media/{sessionId}/{32-byte-random}`，真实 URL 与凭据只存在 Rust 侧；跨 origin 转交时剥离 `Authorization/Cookie`，解析器只拿 `non_credentials()` 头。
4. **异步资源所有权**：`usePluginRequests` 在组件卸载时取消所有在途请求，对"页面已关闭"的迟到结果仍补做 `media.release` 和 `discard_import`，防止资源泄漏。
5. **更新候选防误装**：候选带 `base_hash`，插件在排队期间被改动则丢弃该候选。
6. **重定向每跳重校验**：`network/api.rs:171-190` 每跳调 `target()`（`model::url` + `parse_target_with_mode`，含 DNS 与内网地址判定），HTTPS→HTTP 直接拒绝。
7. **限速/并发/冷却按契约落地**：令牌桶 5/秒上限 15（`network.rs:382`）、每插件并发 6、每主机 4、`Retry-After` 冷却 `sec.min(600)`（`network/api.rs:151-154`）。
8. **代理模式下的 DNS 豁免是安全的**：`pool.rs:158-174` 的 `allow_system_proxy_dns` 豁免只对"未登记为活跃源"的主机生效；而 `validate_target` 是**先**以严格模式解析、**成功后才**登记活跃源，因此真实目标永远走严格校验，豁免只覆盖操作系统配置的代理主机名（插件无法设置 PAC/代理）。属设计正确的取舍。

---

## 六、建议的修复优先级

1. **H1**（索引容错）——用户可感知且影响面最大，改动小。
2. **M2**（回滚快照）——数据一致性，改动中等。
3. **M1**（interrupted 复位）——改动小，收益明显。
4. **M3 / M4**——修正文档或实现之一，让口径一致。
5. **L1–L5 与 Android 选文件按钮**——随版本清理。

---

## 七、本机未能完成的部分（如实说明）

- **Rust 测试未执行**：缺少 Android NDK，`rquickjs-sys` 无法编译。测试的覆盖点我已核对（24 文件 98 个测试），但"全部通过"需要 CI 结果。
- **未做真机运行验证**：本审查是静态通读；没有在 Android/桌面实际启动应用、点按 UI。因此 `pick_plugin_files` 在 Android 的行为、手势的实际手感等未经验证。
- 并行审查（网络/分发/前端/文档一致性）的子代理因本机网关拥堵长时间无输出，本报告的全部结论来自主会话本人逐文件阅读，不依赖子代理。

### 附：网络层二次核实（子代理线索，主会话独立复核）

子代理提出 `pool.rs` 的 `allow_system_proxy_dns` 可能被用来绕过内网校验。我逐步核实后**判定不成立**：
- `validate_target` 先 `resolve_host_cached(host, strict=true)` 做严格解析，**成功后才** `ActiveOriginGuard::enter(host)` 登记活跃源（`pool.rs:158-174`）。
- 因此真实目标在解析时刻尚未登记，必然走严格校验；豁免只覆盖"从未被校验、也不再活跃"的主机名，即操作系统配置的代理主机名。插件无法设置 PAC/代理，不可控。
- 子代理另报的 `DNS_CACHE` 淘汰策略（每次 proxy 代际变化整体清空）属可接受的正确行为（避免跨代际复用旧解析）。
