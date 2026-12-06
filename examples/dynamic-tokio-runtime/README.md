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
示例是一个独立 Cargo workspace，包含已提交的三个 crate。脚本读取示例 workspace 解析出的 Tokio 版本，复制该版本源码到实验目录，仅在副本中
添加 `crate-type = ["dylib"]`，通过 Cargo `--config` 的 `[patch.crates-io]` 覆盖让宿主和两个插件
在同一次 Cargo workspace 构建中复用该产物。不会修改 Cargo registry 源码或
项目原有依赖。两个模式都启用 `-C prefer-dynamic`，因此也会动态依赖 Rust 标准库；
只有 shared 模式修改 Tokio 的 crate type。通过 `cargo run` 自动提供运行所需的
动态库搜索路径。

## 文件与验证流程

```text
dynamic-tokio-runtime/
├── Cargo.toml          # 独立 workspace 和统一 Tokio 依赖
├── host/
│   ├── Cargo.toml
│   └── src/main.rs     # 创建 runtime，动态加载并验证两个插件
├── plugin-a/
│   ├── Cargo.toml      # cdylib
│   └── src/lib.rs      # has_runtime / load / call / destroy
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
4. 宿主从普通线程调用插件，插件使用保存的 Handle 执行 `spawn`，任务内执行
   Tokio timer 并再次检查 runtime 上下文，计算 `41 + 1 = 42`。
5. 等待调用完成，在插件内部释放实例；关闭宿主 runtime，等待 worker 与任务清理，
   最后释放动态库。

C 接口只传递布尔值、整数和 opaque pointer；没有跨边界传递 Rust Handle、Future
或字符串。插件内部使用 `Handle::block_on` 使本实验的 `call` 同步返回，因此只能
从普通线程调用；它不是未来异步 Service ABI 的完整实现。此例专注于 runtime
链接与 TLS，没有接入 Serviceless actor 或实现热卸载协议。

## 已验证结果

本机 macOS、rustc 1.100.0、Tokio 1.53.1（debug 构建）：

| 构建模式 | 插件在宿主 enter 内可见 runtime | 普通线程通过保存的 Handle 执行任务和 timer |
| --- | --- | --- |
| static | false（两个插件均如此） | 不执行，load 返回 null |
| shared | true（两个插件均如此） | 两个插件均返回 42 |

运行结束分别输出 `PASS: static` 和 `PASS: shared`，不符合预期即断言失败。
`otool -L` 确认宿主和两个插件依赖完全相同路径的 `libtokio.dylib`。
Linux 分支会输出 `ldd` 结果，但尚未在 Linux 实测；静态模式的符号绑定行为也可能
因平台、链接器配置而变化，断言会显示与本机结果的差异。

这个结果验证了同次构建的共享 Tokio 方案可行，不代表独立发布的 Rust 二进制具有
稳定 ABI。宿主、插件和共享 Tokio 必须使用匹配的工具链、features 和构建产物。
当前脚本使用 Cargo 的开发目录加载库；部署时仍需处理共享库打包与搜索路径。
插件入口假定有效指针、没有并发 destroy，且任务不会 panic；正式 Service API
还需定义错误返回、panic 处理和关闭协议。
