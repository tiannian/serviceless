# 动态加载插件与共享 Tokio runtime

验证「动态加载服务设计」对话最后提出的构建方案：宿主创建唯一 runtime，
两个运行时加载的 `cdylib` 插件链接同一个 Tokio Rust `dylib`，在宿主
`runtime.enter()` 的作用域内直接使用 `Handle::try_current()`。

从仓库根目录运行（需要 Rust、Cargo、Python 3；首次运行可能下载依赖）：

```sh
python3 examples/dynamic-tokio-runtime/run.py
# 也可以单独运行一组
python3 examples/dynamic-tokio-runtime/run.py shared
python3 examples/dynamic-tokio-runtime/run.py static
```

脚本支持 macOS/Linux，所有生成文件放在根目录 `target/dynamic-tokio-runtime/`。
示例是一个独立 Cargo workspace，包含四个 crate。脚本读取示例 workspace 解析出的 Tokio 版本，复制该版本源码到实验目录，仅在副本中
添加 `crate-type = ["dylib"]`，通过 Cargo `--config` 的 `[patch.crates-io]` 覆盖让宿主和两个插件
在同一次 Cargo workspace 构建中复用该产物。不会修改 Cargo registry 源码或
项目原有依赖。两个模式都启用 `-C prefer-dynamic`，因此也会动态依赖 Rust 标准库；
只有 shared 模式修改 Tokio 的 crate type。通过 `cargo run` 自动提供运行所需的
动态库搜索路径。

## 文件与验证流程

```text
dynamic-tokio-runtime/
├── Cargo.toml          # 独立 workspace 和统一 Tokio 依赖
├── api/
│   ├── Cargo.toml
│   └── src/lib.rs      # C ABI、Callback、状态码与函数签名
├── host/
│   ├── Cargo.toml
│   └── src/main.rs     # 创建 runtime，动态加载并验证两个插件
├── plugin-a/
│   ├── Cargo.toml      # cdylib
│   └── src/lib.rs      # has_runtime / load / submit / stop / destroy
├── plugin-b/
│   ├── Cargo.toml      # cdylib
│   └── src/lib.rs      # 独立插件，同样的验证接口
└── run.py              # 准备 Tokio 副本，构建、执行和打印动态依赖
```

项目结构、Cargo manifest 和 Rust 源码都直接保存在仓库中；脚本不生成项目。
可以直接阅读各 crate，或通过 Cargo 检查、构建静态模式：

```sh
cargo check --manifest-path examples/dynamic-tokio-runtime/Cargo.toml --workspace
cargo build --manifest-path examples/dynamic-tokio-runtime/Cargo.toml --workspace
```

共享模式仍需要准备带 `dylib` crate type 的 Tokio 副本，因此由脚本完成这一步，
再用 Cargo 配置覆盖依赖路径。两个模式使用各自独立的 target 目录。

每个插件都验证以下行为：

1. 宿主未进入 runtime 时，插件获取不到当前 Handle。
2. 宿主进入 runtime 后，static 模式仍获取不到 Handle，shared 模式能够获取。
3. shared 模式的 `load` 保存 Handle；随后宿主退出 `enter` 作用域。
4. 宿主从普通线程调用 `submit`，传入 request ID、数值、回调函数和宿主上下文。
   插件使用保存的 Handle 执行异步任务和 timer，通过回调返回结果。
5. 宿主调用 `stop`，等待所有已接受任务及回调完成，验证结果并销毁插件实例，
   然后释放宿主回调上下文；关闭 runtime 后才释放动态库。

## 回调协议和所有权

`api` crate 定义共享 C ABI，`Callback` 用 `#[repr(C)]` 明确布局：

```rust
pub struct Callback {
    pub user_data: *mut c_void,
    pub reply: unsafe extern "C" fn(*mut c_void, u64, i32, u32),
}
// reply(user_data, request_id, status, result)
```

宿主的 `on_reply` 函数保存在宿主程序中，`user_data` 指向宿主分配的
`HostContext`。插件只借用上下文指针，既不解释其布局，也不释放它。
回调将 request ID、状态和结果复制进宿主的 channel，后续业务处理留在宿主侧。
请求可以乱序完成，因此结果通过 request ID 对应，不依赖回调顺序。

`submit` 仅提交任务，不等待异步结果。返回 `OK` 表示已接受，在任务正常执行时
恰好回调一次；返回 `INVALID_ARGUMENT` 表示拒绝，不产生回调。
异步计算的失败由回调状态表示，例如 `u32::MAX + 1` 返回 `OVERFLOW`。
任务 panic/取消由 `stop` 返回 `TASK_FAILED` 表示，此时不能承诺每个请求都有回调。

回调在 Tokio worker 上执行，可能并发，也可能早于 `submit` 返回。
宿主上下文必须线程安全，且存活到 `stop` 完成。回调不能阻塞、panic，或重入
`stop/destroy`。本例不跨库传递 Rust Handle、Future、channel、Box 或字符串；
channel 和上下文的分配、访问与释放都在宿主完成。

关闭顺序：

```text
停止提交 → stop（等待所有任务和回调）→ destroy
→ 释放宿主回调上下文 → 关闭 runtime → 释放插件动态库
```

示例的 `stop` 使用 `Handle::block_on`，应从普通线程调用，并保证宿主 runtime
仍在运行。`submit/stop/destroy` 不能并发访问同一个实例。`stop` 会拒绝后续提交，
即使某个任务失败，也会继续等待其余任务结束。宿主仅在成功完成 stop 后回收上下文，
验证失败时宁可泄漏该上下文，也不会让工作线程回调已经释放的内存。

此例尚未接入 Serviceless actor，也没有实现完整的热卸载或取消协议。

## 已验证结果

本机 macOS、rustc 1.100.0、Tokio 1.53.1（debug 构建）：

| 构建模式 | 插件在宿主 enter 内可见 runtime | 普通线程通过保存的 Handle 执行任务和 timer |
| --- | --- | --- |
| static | false（两个插件均如此） | 不执行，load 返回 null |
| shared | true（两个插件均如此） | 两个插件均通过回调返回 42、10 和 OVERFLOW |

两个插件都验证了：三条请求回调各一次、request ID 和结果匹配、宿主回调可见共享
runtime、无效实例及 stop 后的提交被拒绝且不产生回调、stop 后安全释放上下文。

运行结束分别输出 `PASS: static` 和 `PASS: shared`，不符合预期即断言失败。
`otool -L` 确认宿主和两个插件依赖完全相同路径的 `libtokio.dylib`。
Linux 分支会输出 `ldd` 结果，但尚未在 Linux 实测；静态模式的符号绑定行为也可能
因平台、链接器配置而变化，断言会显示与本机结果的差异。

这个结果验证了同次构建的共享 Tokio 方案可行，不代表独立发布的 Rust 二进制具有
稳定 ABI。宿主、插件和共享 Tokio 必须使用匹配的工具链、features 和构建产物。
当前脚本使用 Cargo 的开发目录加载库；部署时仍需处理共享库打包与搜索路径。
插件入口假定有效指针，并遵守上述并发与关闭约定；正式 Service API 还需要定义
超时、取消与 runtime 提前关闭等情况下的终态通知。
