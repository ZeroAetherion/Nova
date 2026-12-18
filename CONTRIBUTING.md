# Contributing to Nova & Echo

Thanks for your interest in Nova! Bug reports, ideas, testing on hardware I don't have and pull requests are all welcome.

## Ways to help

- **Report a bug.** On Windows, the quickest way is Nova's tray icon → **Report an Issue…**. It collects the logs for you. Otherwise use the [bug report form](https://github.com/ZeroAetherion/Nova/issues/new/choose).
- **Test on new hardware.** Intel GPUs (Quick Sync), KDE Plasma on Linux and AMD GPUs with AV1 have had little or no real-world testing. A log from one of those is genuinely useful.
- **Share an idea** in [Discussions](https://github.com/ZeroAetherion/Nova/discussions) or as a [feature request](https://github.com/ZeroAetherion/Nova/issues/new/choose).
- **Send a pull request.** For anything bigger than a small fix, please open an issue or discussion first, so we can agree on the approach before you put in the time.

Security problems go privately through [SECURITY.md](SECURITY.md), never into a public issue.

## Building

The repository is one Cargo workspace (`nova-core`, `nova-server`, `nova-relay`, `echo-client`, `echo-android`, `echo-xbox`) plus the Android Gradle project in `android/` and the Xbox UWP project in `xbox/`.

```powershell
cargo build --release              # nova-server.exe + nova_shim.dll in target/release/
cargo test --workspace --locked    # what CI runs on every push and pull request
```

The host build needs Rust stable and Visual Studio's C++ build tools, since `build.rs` compiles the C++ encoder shim. The [README](README.md#building-from-source) covers the installer, Linux and the clients.

## Before you open a pull request

- `cargo test --workspace --locked` passes.
- If you changed a public type in `echo-client` or `nova-core`, run `cargo check --workspace` too. It builds the Android and Xbox bridges, which per-crate builds miss.
- Keep dependencies minimal and the hot path allocation-free. Nova is built to be small and low-latency.
- Never add a load-time import of a GPU vendor runtime (NVIDIA, AMD or Intel) to the shim. Nova must start on a PC without that vendor's driver, and CI checks this.
- Describe what you changed and how you tested it, and on which hardware if it touches capture, encoding or input.

## Licence

Nova and Echo are dual-licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). Unless you say otherwise, anything you submit for inclusion is licensed the same way, with no additional terms.
