# Nova Project Documentation & Instructions

## ⚠️ READ FIRST — this file covers the Nova HOST only

The repo is a **Cargo workspace**, not a single crate: `nova-core`,
`nova-server`, `nova-relay`, `echo-client`, `echo-android`, `echo-xbox`, plus an `android/`
Gradle project. Everything below describes the Nova host (`nova-server`) and is
accurate for it.

**Echo — Nova's own native client — is not documented here.** It has its own
handoffs, and they are the authority for anything client-side:

| Doc | Covers |
|---|---|
| `HANDOFF_ECHO_P2P.md` | hole punching, relay signalling, sealed media, RUDP |
| `HANDOFF_ECHO_ANDROID.md` | the Android app, JNI surface, NDK toolchain |
| `HANDOFF_ECHO_INPUT.md` | mouse/keyboard, latency diagnosis, microphone passthrough |
| `HANDOFF_ECHO_AUDIO.md` | downstream game audio, ghost-sink isolation, A/V sync engine |
| `HANDOFF_ECHO_XBOX.md` | the Xbox/UWP client — **LIVE**: the C ABI bridge, the CRT rule, MF decoding, the decode pixel-rate budget, the input architecture |

**Host-side changes Echo made that ARE in this file's territory:**

- **`audio_shim.cpp`'s ghost-sink resolver is now two lists** (2026-08-16).
  `kGhostSinkNames` is an ordered preference for where host audio may be *sent*
  (Steam Streaming Speakers → NVIDIA Virtual Audio); `kNotPlaybackNames` is a
  superset used only negated, for where crash recovery may restore the default
  output. **VB-CABLE is deliberately absent from the first and present in the
  second** — the Echo microphone renders into it, and a ghost sink on the same
  cable feeds game audio back to the remote user as their own microphone.
  Deleting it from one shared list would have moved the bug, not fixed it.
- **The Master forks audio at the `AudioFrame` hop** (`lib.rs`). The RTP:48000
  path Moonlight uses is untouched; a sealed copy additionally goes to any live
  Echo session. Capture and encode are shared wholesale — Echo added framing.
- **Echo sessions negotiate 20 ms audio frames** where Moonlight negotiates 5.
  This is per-Worker-session, so a Moonlight client sharing the pipeline gets
  20 ms too — accepted deliberately over transcoding the same audio twice.
- **`src/touch.rs` — native touch injection** (2026-08-24), for Echo's
  touchscreen mode. `CreateSyntheticPointerDevice(PT_TOUCH, 10)` +
  `InjectSyntheticPointerInput`, dispatched from `input.rs` on the Nova-private
  magic `0x4E544348` (`NTCH`) and released by `input::stop_session`. Two things
  to know before touching it: **the injection API is frame-based** — every call
  must carry every contact on the glass, because absence from a frame is how a
  lift is expressed, which is why the module holds a reassembly buffer — and
  **`ptPixelLocation` is virtual-desktop pixels**, not `SendInput`'s 0–65535
  space, so the mouse path's `virtual_desktop_to_absolute` must *not* be applied
  (it lands every touch in the desktop's top-left corner). Needs the
  `Win32_UI_Input_Pointer` **and** `Win32_UI_Controls` features together — the
  `POINTER_TYPE_INFO` union's fields are cfg-gated on the other one. Full record:
  `HANDOFF_ECHO_INPUT.md` §11.
- **`src/gamepad_mouse.rs` — controller mouse mode** (2026-09-06). **Start +
  Select** toggles a cursor-driving mode: right stick moves the pointer, right
  trigger left-clicks, left trigger right-clicks, and gamepad forwarding to the
  game stops while it is on. Deliberately **host-side rather than in a client**,
  because every client sends the same `NV_MULTI_CONTROLLER_PACKET` — so Moonlight
  on any platform, Echo, and the not-yet-written Xbox frontend all get it without
  implementing anything. Hooked from `input::handle_input_packet`'s gamepad arm,
  which hands it first refusal on every pad frame. See the Current Phase section
  for the three rules that are load-bearing (pad neutralisation on the toggle
  edges, the driver thread, sub-pixel accumulation).
- **Controller rumble flows host → client** (2026-10-09). `input.rs` starts a
  ViGEm notification listener per plugged pad (vigem-client feature
  `unstable_xtarget_notification`), dedupes, and hands changes to a sink: the
  Worker relays `ControlMsg::Rumble` (IPC tag 24) and the Master fans out to
  Moonlight (`control::queue_rumble`, Sunshine `0x010b`) and to Echo
  (`SessionManager::set_rumble`, sealed `0xE7` from `nova_core::rumble_channel`,
  sent on `media_supervisor`'s 2 ms tick). **Not over the Echo control tunnel**
  — it is client-pulled request/response and cannot carry host pushes. Every
  datagram is the whole state; the host repeats + refreshes, the client's 1 s
  watchdog stops orphaned motors. The monolithic `run()` installs a
  Moonlight-only sink. Logs: `📳` in both `nova.log` and `nova-service.log`.

## Project Scope
Nova is an ultra-low footprint, native Rust game-streaming host.
**Goal:** Flawlessly mimic GeForce Experience so Moonlight clients can connect.
**Architecture:**
- Async backend (`tokio` / `hyper`) for networking, mDNS, and pairing (HTTPS/XML).
- Native C++ FFI shim (`shim.cpp`) compiled to `nova_shim.dll` — zero-copy DXGI-to-NVENC hardware encoding.
- Architecture targets: High performance, ultra-low latency, and minimal portable `.exe` footprint.

## ⚠️ READ FIRST — Nova is THREE processes (Session-Survival Architecture, Phase 16)

Anything below describing Nova as "ONE interactive elevated process" is pre-Phase-16 history. Current process model — one binary, four modes:

| Mode | Identity / session | Owns |
|---|---|---|
| `--service` (**Master**, `NovaService`) | LocalSystem, Session 0 | ALL networking: `pairing.rs`, `rtsp.rs`, `control.rs`, `rtp.rs`, `session_negotiate.rs`, mDNS, `RtpSender`, audio TX, Worker supervision |
| `--worker` (**Worker**) | elevated USER, console session | `capture/`, `encoder.rs`, `virtual_display.rs`, `audio.rs` capture, `input.rs`, `tray.rs` |
| `--system-input-helper` | **SYSTEM primary token**, console session | secure-desktop mouse/keyboard injection ONLY; spawned per lock-screen interlude, killed on unlock |
| (no flag) | elevated USER | legacy monolithic `run()` — still intact as a fallback; **mirror Worker-loop changes here** |

- **IPC:** `\\.\pipe\NovaControl` + `\\.\pipe\NovaMedia` (Master↔Worker), `\\.\pipe\NovaInput` (Master→input helper). Hand-rolled `[u32 len][u8 tag][payload]` framing in `src/ipc.rs`. Toggle: `service.rs WORKER_SPLIT_ENABLED` (true).
- **Why three:** WGC's broker fails under SYSTEM (`0x80070424`) ⇒ capture must be the interactive user. The Winlogon desktop's ACL admits only SYSTEM ⇒ DDA capture impersonates a service-supplied SYSTEM token. **UIPI judges the injecting process's PRIMARY token** ⇒ input at the credential provider needs a SYSTEM-primary process. Session 0 can't `SendInput` into the console session at all ⇒ the Master can never inject on the Worker's behalf. Each boundary is load-bearing; do not "simplify" by merging processes.
- **Never re-litigate these (all live-confirmed dead ends):** host-as-SYSTEM (breaks WGC); Master-side input injection (session-local `SendInput`); a kernel-mode virtual HID driver (ViGEmBus is gamepad-only; FakerInput unmaintained; cf. the VAD attestation-signing wall).
- **Secure-desktop flags are ON and correct:** `dda.rs DDA_SECURE_DESKTOP_ENABLED` + `input.rs SECURE_DESKTOP_INPUT_ENABLED`. The 2026-07-30 "local physical input deadlock" that once justified disabling them was a **misdiagnosis** — the user's wired mouse/keyboard never froze; only REMOTE input did, which was the UIPI swallow. Physical HID input is never affected by desktop attachment. Do not re-quarantine on that basis.
- **Logs are per-process:** `nova-service.log` (Master), `nova.log` (Worker), `nova-input.log` (input helper). Read the right one — a Worker-side symptom is invisible in the Master's log and vice versa.
  - `🔭` (nova.log, on change only) = capture size/format → encoder size/format + dst rect. Format codes: `0x57` BGRA8, `0xA` FP16, `0x67` NV12, `0x68` P010. `🎨` = a DDA format change on a real desktop frame and should never appear; `✅ DDA duplication active … fmt=` reports the ACTUAL format and says when DXGI declined the requested one.
  - **Standard (non-admin) Windows accounts cannot host the elevated Worker** (`ERROR_ELEVATION_REQUIRED`); `service.rs` detects it per session and the SYSTEM Worker drives the VDD instead. If a host unexpectedly comes up as the fallback, grep `↳ interactive spawn failed` first.
  - Before assuming a crash, check the event log: `Get-WinEvent -FilterHashtable @{LogName='System'; Id=@(41,1074,6005,6006,109)}`.

## Developer Rules for Claude
1. **Always verify:** Before executing changes, audit the Rust `Cargo.toml` and `build.rs` to ensure no hallucinated static links are injected into the NVENC pipeline.
2. **Performance First:** Keep dependencies minimal. Prioritize zero-copy transfers (DXGI to NVENC).
3. **Workflow:** I (the user) will use this chat to coordinate tasks. You have access to workspace files via Claude Code. Use this to audit code and apply edits directly. If a build fails, analyze the compiler output, identify the specific missing library or header, and fix the `build.rs` or shim pathing.
4. **Consistency:** Ensure pairing logic (port 47989) and discovery (mDNS) stay compliant with the GameStream protocol.
5. **Build output:** `cargo build --release` produces two files that must be deployed together: `nova-server.exe` and `nova_shim.dll` (both in `target/release/`). The DLL is built by `build.rs` via `cl.exe` + `link.exe /DLL` and copied automatically.

## 2027-01-01 (latest): **Per-session HDR range + the public address from STUN** (branch `fix/android-hdr-touch-wol`, host deployed)

- **HDR10 code range is negotiated per Echo session.** `start_session` may carry
  `hdr_range: "limited"`; the grant echoes what was given. Only Echo for Android
  asks (`HANDOFF_ECHO_ANDROID.md`, last section: it did not fix the Pixel
  washout, the client's FP16 GPU path does). Everyone else stays full range. Path: `ConfigureStart.hdr_limited`
  (trailing byte) -> `encoder::set_hdr_limited_range` -> shim `SetHdrLimitedRange`,
  latched at encoder open so **the pixels and the VUI always change together**.
  Same codec and size normally do not rebuild the encoder, so
  `apply_configure_start` rebuilds it when `encoder::hdr_range_stale()`. Test
  (ignored, GPU): `hdr_code_range_matches_the_signalled_range`, passed on the
  RTX 5070; AMF's limited path is compile-verified only, VPL's too.
- **Relay address order: `advertise_url` -> UPnP -> STUN -> LAN**
  (`echo/discovery.rs`). Registration waits up to 8 s for STUN and re-registers
  when the address changes. STUN only knows the address, not whether the ports
  are open: TCP 8443 and UDP 47998 must be forwarded (**never 48011**). A VPN on
  the PC makes STUN report the VPN's address. Log: `public address ... from STUN`.

- **Echo for Android 0.1.3 (`versionCode` 4)**, for the Play closed track. Android
  only: the host is still 0.1.2 and its changes above ship with the next host
  release. An older host ignores `hdr_range` and streams full range, which the app
  handles.

## 2026-12-21: **v0.1.2 — the microphone needs VB-CABLE, and now Nova installs it** (branch `fix/echo-mic-vbcable-installer`)

**Symptom:** after a fresh install the Echo microphone did nothing. **Cause:**
VB-CABLE was never installed (the installer did not offer it), `mic::start`
failed (`🎤 microphone disabled: no active render endpoint matching "CABLE
Input"`) and `spawn_mic_passthrough` returned for good, so even installing it
later needed a service restart. The client side was fine (12,000+ packets
authenticated, 0 refused).

- **Installer task `vbcable`** (ticked, hidden when the `VBAudioVACMME`
  service key exists) runs `nova-server --install-vbcable <log>` in
  `BeforeServiceStart`. Exit codes = `vbcable::Outcome`: 0 installed, 3
  already, 2 setup closed without "CABLE Input" (⇒ `NeedRestart` when the
  service key exists), 1 download/checksum/signature, 4 setup did not start.
  Skipped in silent installs (VB-Audio's setup needs a click).
- **`src/vbcable.rs`:** downloads the pinned
  `VBCABLE_Driver_Pack46.zip` (SHA-256 `BC44E897…45B6EB90`) with PowerShell
  (`.status()`, never `.output()`), checks VB-Audio's Authenticode signer
  (`BUREL VINCENT`), unzips, **saves the default playback + recording
  devices** (`audio::save_defaults_for_installer`), runs
  `VBCABLE_Setup_x64.exe` VISIBLY (the user clicks "Install Driver"), restores
  the defaults wherever the cable took them (twice: after setup and after the
  endpoints appear), waits ≤20 s for "CABLE Input". **A new pack = a new hash.**
- **The Master no longer gives up.** With the cable missing it keeps the mic
  inbox, authenticates datagrams and drops them, polls for the cable every 3 s
  and starts the renderer when it appears (`🎤 VB-CABLE is installed —
  microphone passthrough is on`), and while a client's authenticated mic audio
  arrives it sends **`ControlMsg::PromptInstallVbCable` (IPC tag 26)** at most
  once a minute. The Worker asks with a Yes/No box **once per Worker
  lifetime** (a "No" holds until the next sign-in; no permanent marker) and
  installs the same way. Any other `mic::start` failure (the ghost-sink
  collision) is still permanent.
- **Licensing, as decided with the operator:** VB-Audio's site allows
  distributing the package as is with an application under the donationware
  model; its readme forbids integrating it in another installer without the
  author's agreement. Nova therefore does not ship it and does not run it
  silently: it fetches VB-Audio's unmodified package from VB-Audio's server
  and shows VB-Audio's own setup. Credit lines (README, THIRD_PARTY_NOTICES,
  the prompts): "The origin of VB-CABLE : www.vb-cable.com" and "VB-CABLE is a
  donationware, all participations are welcome." Every user-facing text says
  **without VB-CABLE, microphone passthrough does not work.**
- **No ghost sink ⇒ the host's speakers are MUTED for the stream** (same
  fresh-install test: game audio played out of the TV AND the PC, because a
  PC without Steam has no `kGhostSinkNames` endpoint). `SinkGuard::engage`
  now calls `audio::mute_host_speakers` there: it mutes the default output
  only if it is not already muted AND reports **hardware** mute
  (`EndpointMuteState` bit 1, shim) — measured on the Realtek: loopback peak
  identical muted and unmuted; a software-only mute is applied by the engine
  and could silence the loopback, so it is left playing with a log line.
  Claim-once restore on SinkGuard drop + `emergency_restore_default_endpoint`,
  file `nova_speaker_mute.txt` beside the exe, healed by
  `heal_speaker_mute_at_startup` (Worker, monolithic `run()`, Master mic
  thread). Logs: `🔇 Audio: client-only — no streaming sink, so "…" is muted`,
  `🔊 Audio: host speakers unmuted`.
- **The mic default switch already existed** (`engage_default_capture`, on
  the first authenticated mic packet: default recording device → "CABLE
  Output" for all three roles, restored at session end). An app with its own
  microphone selected, or one opened before the switch that does not follow
  default changes, keeps using the physical mic — that is the app's setting.
- Versions: host 0.1.2 (`Cargo.toml`, `nova.iss`). Local ISCC builds need
  `target\release\nova_shim.dll`: a `-p nova-server` build leaves it in
  `target\release\build\` only.

## 2026-12-18: **Linux port, Phase 7 — zero-copy NVENC, HDR10 on NVENC, the .deb and `nova-install.sh`** (branch `feat/linux-phase7`)

Developed natively on the new dev box: **Pop!_OS 24.04, COSMIC (Wayland)**,
RTX 5070 (driver 595, `renderD129`, drives the monitor so COSMIC composites
on NVIDIA) + the Raphael iGPU (`renderD128`, VA-API H.264/HEVC). The WSL
notes below are history for this box.

- **Zero-copy DMA-BUF into NVENC** (`shim/egl_dmabuf.{h,cpp}`, Linux only;
  libEGL is `dlopen`'d, every GL entry point via `eglGetProcAddress`). Path:
  DMA-BUF → EGLImage on the EGL device matching the CUDA device
  (`EGL_CUDA_DEVICE_NV`, surfaceless GL) → `glCopyImageSubData` into ONE
  GL-owned texture registered with CUDA once per size → `cuMemcpy2D` → the
  existing scale kernel → NVENC. **Two NVIDIA facts that are load-bearing:**
  CUDA reads zeros from a texture that is only an EGLImage sibling (hence the
  copy), and exporting a texture as a DMA-BUF drops its contents (the test
  buffer is filled after export). Imports are cached (8, keyed by inode +
  layout). CUDA's GL interop entry points are optional in `cuda_driver`.
  **The GPU copy is a `glBlitFramebuffer`, never `glCopyImageSubData`**: a
  raw texel copy moves the driver's internal storage, and NVIDIA stores an
  imported `AR24` (PipeWire BGRA, COSMIC's format) with R and B the other way
  from its label — the first live COSMIC stream had red and blue swapped
  while XR24/XB24/AB24 were right. The blit converts by meaning, so the CUDA
  array is always R-first and the DMA-BUF upload has **no swap flag**
  (`rgb_byte_order_is_rgbx` is for shared memory only). 10-bit blits into an
  RGB10_A2 texture first, then raw-copies into the registered RGBA8 one.
  Test `nvenc_dmabuf_colours_as_a_compositor_draws_them` draws red/blue/cyan
  THROUGH each of the 8 labels; a test that writes and reads the same raw
  bytes cannot catch this.
- **Modifier negotiation** (`linux/capture.rs` `DmabufOffer`): NVENC offers
  the modifiers NVIDIA's EGL can import (12 block-linear ones for XR24 on
  this GPU; one = MANDATORY Long, several = Enum with DONT_FIXATE), VA-API
  keeps LINEAR only, **shared memory is always the last EnumFormat** (so a
  portal never runs out of formats). A buffer that will not import drops its
  modifier and renegotiates (`Capture::drop_modifier`). `NOVA_CAPTURE_SHM=1`
  forces shm. `📺 Capture:` logs the modifier.
- **HDR10 on NVENC** (Linux): P010 full range, BT.2020 NCL, PQ — the
  Windows shaders' format — with MDCV/MaxCLL SEI on HEVC IDRs (shim copy of
  Windows' `BuildHdrSei`, `[hdr]` luminance from nova.toml). Kernels in
  `shim/cuda_kernels.cu`, compiled to PTX by **clang's NVPTX backend, no
  CUDA toolkit** (`sh nova-server/shim/gen_cuda_kernels.sh` regenerates the
  committed `cuda_kernels_ptx.h`): 10-bit/PQ sources to BGRA (SDR session:
  PQ tone-mapped at `sdr_white_nits`), any source to P010 (SDR placed at
  `sdr_white_nits`). **Honest offer:** HEVC Main10 (`0x200`) is advertised
  only when the NVENC HDR probe passed AND the last captured frame was 10-bit
  PQ/BT.2020 (`encoder::hdr_offered`, `🌈` log); AV1 Main10 never (Windows
  parity). COSMIC delivers SDR today, so Linux streams SDR until a desktop
  hands over HDR. VA-API HDR not done.
- **Packaging** (`nova-server/packaging/linux/`):
  - `nova-install.sh` — universal, modular (sourceable functions,
    `nova_main` only when executed): apt/dnf/pacman/zypper runtime packages
    + per-GPU VA-API driver + zenity/notify, uinput rule, `--user`
    (~/.local, default) or `--system [--prefix] [--destdir]` (image baking,
    touches nothing outside DESTDIR), launchers, `--uninstall`.
    `nova-setup.sh`/`nova-uninstall.sh` are now thin wrappers.
  - `build-deb.sh <bin dir> <out dir>` → `nova-server_<ver>-1_amd64.deb`,
    layout **from `nova-install.sh --system --prefix=/usr --destdir`**:
    `/usr/bin/nova-server`, `/usr/lib/nova/` (libnova_vaapi.so, helpers, a
    `nova-server` link to `/usr/bin`), `/usr/lib/systemd/user/nova.service`
    (text from `nova-server service unit EXE`, one definition), udev rule +
    modules-load in `/usr/lib`, 4 desktop entries, icon, man page, DEP-5
    copyright (FFmpeg LGPL for the plugin). Depends from dpkg-shlibdeps +
    pipewire/wireplumber/xdg-desktop-portal/udev. Maintainer scripts reload
    udev, daemon-reload + `try-restart` (upgrade) for each logged-in user's
    manager (`systemctl --user -M user@`), `disable --now` on remove. Lintian
    `--pedantic` clean with five justified overrides.
  - **Start at sign-in is opt-in**: the package never enables the unit.
    `nova-launch.sh` (the "Nova" app entry) asks once (marker
    `~/.config/nova/.asked-start-at-sign-in`), else starts the unit, else a
    detached host; the tray toggles it later. `service.rs` recognises a
    packaged unit whose `ExecStart` is this binary: enable/install only
    `enable` it and remove a shadowing `~/.config` unit Nova wrote;
    `uninstall` disables and leaves the file to the package.
  - New CLI: `nova-server running` (exit 0/1), `nova-server service unit EXE`.
- **CI**: a new Linux step builds the .deb, fails on any lintian error or
  warning, `apt install`s it for real, checks the installed host finds its
  plugin and systemd accepts the unit, then removes it and checks nothing is
  left. The bundle now carries `nova-install.sh` + `nova-launch.sh`.
- **Tested here:** `nvenc_dmabuf_import`, `nvenc_linux_hdr`,
  `nvenc_linux_smoke` (ignored, real GPU) pass; workspace Linux tests pass;
  .deb install → upgrade → remove → purge in a scratch dpkg root; apt
  resolves its Depends; `nova-install.sh` user install/uninstall + system
  DESTDIR. **Not yet:** the live COSMIC portal negotiating DMA-BUF (needs a
  Share click), a real `apt install` of the .deb on this box, the dnf /
  pacman / zypper paths (no containers here), HDR from a real portal, and the
  Windows build of the shim changes (CI).

## 2026-12-18: **Release v0.1.1 — versions tick on every release from now on**

**Versions shipped:** Nova host **0.1.1**, Echo for Android **0.1.1**
(`versionCode` 2), Echo for Xbox **0.1.7.0** (uploaded to Partner Center).
GitHub Release `v0.1.1`: `Nova_Setup_0.1.1.exe`, `echo-android-v0.1.1.apk`,
`SHA256SUMS.txt`.

**The version rule: every release bumps.** Nova sat at 0.1.0 through three
betas, so the installer, the file resources and Installed Apps all said the
same thing for different builds. From now on each release takes the next patch
number (0.1.2, 0.1.3, …), and a minor bump is a deliberate decision. Where it
lives:

| What | Where | Rule |
|---|---|---|
| Host (nova-server, nova-relay, shim resources) | `Cargo.toml` `[workspace.package] version` | then `cargo update -w --offline` so `Cargo.lock` follows (CI is `--locked`) |
| Installer | `nova.iss` `MyAppVersion` + `MyAppFileVersion` | both equal to the workspace version; `OutputBaseFilename` derives `Nova_Setup_<version>` |
| Android | `android/app/build.gradle.kts` `versionName` + `versionCode` | `versionName` = the release version, `versionCode` +1 every release (Android refuses a lower or equal code as an update) |
| Xbox | `xbox/EchoXbox/Package.appxmanifest` `Version` | its own series (0.1.7.0 …), fourth field always 0 (Store rule) |
| Tag | `v<workspace version>` | CI's "Check versions agree" fails a tag that does not match |

**Releasing with a `v*` tag.** `release.yml`'s `release` job creates a
**draft** release on a new `v*` tag, attaching the installer, the three loose
binaries and its own `SHA256SUMS.txt`. If the release already exists it
re-uploads those files with `--clobber`, overwriting a hand-made
`SHA256SUMS.txt`. So: push the tag, let CI create the draft, then replace the
assets with the release set (installer + APK + a `SHA256SUMS.txt` covering
both), write the notes, and publish. Never re-push or re-run a tag after
publishing.

**The Android APK's signing key changed in 0.1.1.** The beta APKs were
debug-signed on the old dev box (signer SHA-256 `31fb18e8…4317d55`); the
rebuilt box has a new `~/.android/debug.keystore` (`bef5866d…2daaa78a`), so
a beta install had to be uninstalled (losing its pairing) before 0.1.1 would
install — the release notes say so. **Back up `~/.android/debug.keystore`
now**: the next release must be signed with the same key or every user
uninstalls again. Moving to a dedicated release keystore is a one-time change
of the same kind, so do it before many users install, or not at all.

Also in this release (PRs #18–#20): the host answers an untrusted Echo client
with RPC code `not_paired` (`rpc::refuse_unpaired`) instead of closing
silently; `echo-client` tags that and a changed host certificate as
`not_paired` / `host_identity_changed` (`control::pairing_error_code`), the
reconnect supervisor treats both as refusals, and Android and Xbox mark the
host unpaired on them; Android no longer hangs after pairing (the pairing
run's `closed` now retires the handle and clears `connected`); the RTP bind
on 47998 retries `AddrInUse` for 15 s (`RtpSender::bind_retrying`) instead of
panicking on a quick restart.

**Dev box rebuilt (2026-12-18):** a fresh Windows install with VS 2026
Community (Desktop C++, UWP, and the v143 UWP toolset the Xbox project is
pinned to), rustup stable, `cargo-ndk`, MSYS2, Python 3.13, OpenJDK 17
(`JAVA_HOME`), Android SDK 35 + NDK r27 (`ANDROID_HOME`, `ANDROID_NDK_HOME`).
Local builds work end to end: host, APK, Xbox `.msix` and `.msixupload`.

## 2026-12-18: **A bare-metal Windows PC: static CRT, firewall rules, bundled ViGEmBus** (branch `fix/windows-bare-metal-installer`)

A fresh Windows 11 install could not run the installer's result at all.
Measured from the Beta-3 binaries' import tables: **nova-server.exe,
nova-relay.exe and nova_shim.dll all needed the Visual C++ Redistributable**
(VCRUNTIME140; the shim also MSVCP140 + VCRUNTIME140_1), which a clean PC
does not have. Everything else they import ships with Windows.

- **The C runtime is linked statically.** `.cargo/config.toml` sets
  `+crt-static` for `x86_64`/`aarch64-pc-windows-msvc`; `build.rs` compiles
  the shim and libvpl `/MT`. Each module carries its own CRT and heap, which
  is safe only because **nothing allocated on one side of the shim FFI is
  freed on the other** (exports fill caller-owned buffers or hand out
  Win32/COM handles) — keep it that way. A `RUSTFLAGS` env var replaces the
  config's flags (`xbox/build-bridge.ps1` sets crt-static itself).
- **CI: "Check every import is part of Windows"** replaces the shim-only NVENC
  check. `dumpbin /dependents` on all three binaries; every load-time import
  must be on an inbox allowlist (or `api-ms-win-core-*`, or `nova_shim.dll`).
  `vcruntime*`, `msvcp*` and `api-ms-win-crt-*` fail it, so a C dependency
  that ignores crt-static (the cmake-built `aws-lc-sys`, `audiopus_sys`) is
  caught there. `nvEncodeAPI64.dll` is the only allowed delay import and must
  be present; nvcuda/amfrt64/VPL must not appear at all.
- **Firewall (`nova.iss` `ConfigureFirewall`).** NovaService runs as
  LocalSystem, so Windows never shows its "allow this app" prompt and every
  inbound packet was dropped silently. Four program-based inbound rules,
  `profile=any`: `Nova Server (TCP)`, `Nova Server (UDP)`, `Nova Echo Relay
  (TCP)`, `Nova Echo Relay (UDP)` (the relay is TCP-only today). Each is
  deleted by name before it is added (no duplicates on upgrade) and
  `[UninstallRun]` deletes all four. **The router rule is unchanged: never
  forward 48011** — these open only the PC's own firewall.
- **ViGEmBus 1.22.0 is bundled** (`build-support/fetch-redist.ps1` downloads
  it into the gitignored `build-support/redist/`, checking SHA-256
  `89220a78…014c6a` and the Nefarius signature; CI runs it before ISCC; **run
  it before a local ISCC too**). Setup runs it `/exenoui /qn /norestart` only
  when `HKLM\SYSTEM\CurrentControlSet\Services\ViGEmBus` is absent; 3010/1641
  ⇒ `NeedRestart`. Uninstall leaves it (other software uses it). Notice:
  `licenses/ViGEmBus-BSD-3-Clause.txt`. **The Worker's old MSI auto-installer
  is gone** — its URL (`v1.22.0.0/ViGEmBusSetup_x64.msi`) was a 404, so it had
  never worked; the startup prompt-and-download remains as the fallback.
- **Setup no longer finishes silently on a dead service.**
  `VerifyServiceStarted` (AfterInstall of `sc start`) waits ≤20 s for
  NovaService to run, then ≤30 s for a `nova-server.exe` in the installer's
  own session (the Worker: tray + PIN dialog), and shows which failed.
- **UAC:** `PrivilegesRequired=admin` was already there, with no
  `PrivilegesRequiredOverridesAllowed`; now documented as deliberate.
- **CI-verified (run 50331006029):** static CRT works with every C dependency
  (aws-lc-sys and audiopus_sys included), so **no vc_redist fallback was
  needed**. Imports now — nova-server.exe: system DLLs + nova_shim.dll only;
  nova_shim.dll: advapi32, dxgi, d3dcompiler_47, ole32, kernel32 (delay:
  nvEncodeAPI64); nova-relay.exe: kernel32, ntdll, ws2_32, advapi32, bcrypt,
  bcryptprimitives, one api-ms-win-core. Workspace tests pass crt-static.
  **Not yet run on hardware:** the installer on a fresh PC (ViGEmBus's silent
  switches, the firewall rules, the start check).
- **Not bundled, by licence or nature:** VB-CABLE (Echo mic; downloaded
  from VB-Audio at install time since 0.1.2, see the 0.1.2 section) and Steam Streaming Speakers (the ghost sink; comes with
  Steam). Without the latter the host's speakers keep playing during a stream.

## 2026-12-17: **Linux port, Phase 6 — gamepads over uinput + the first Linux Preview release** (branch `feat/linux-phase6`)

Phase 5 merged as PR #15 (`a6747b8`). Its CI first failed on a real bug the
new `nova.log` check caught: the global `NvencCudaPipeline g_pipe`'s
destructor ran `Close()` at every process exit, and `Close()` asked for the
CUDA driver unconditionally — on a box without NVIDIA that loaded libcuda at
exit and printed `[CUDA] libcuda.so.1 is not installed` to stdout, even for
`nova-server log-path`. `Close()` now looks the driver up only with a context
(`a2463dd`; shared with Windows' `g_cuda`, same behaviour there).

- **`src/linux/gamepad.rs` — virtual Xbox 360 pads.** One per controller the
  client plugs in (`activeGamepadMask`, `MAX_PADS` = 4, Windows' number),
  declared **exactly as the kernel's `xpad` declares a wired 360 pad**: name
  `Microsoft X-Box 360 pad`, `BUS_USB` 045e:028e version 0x0110, BTN_A…
  BTN_THUMBR, sticks ±32768 (fuzz 16, flat 128), triggers ABS_Z/ABS_RZ 0..255,
  d-pad as HAT0X/HAT0Y, **Y axes inverted with a bitwise NOT** (xpad's `~`).
  That identity is the compatibility story: SDL, Steam Input, Proton and
  browsers map by vendor/product id, and udev's `ID_INPUT_JOYSTICK` tag hands
  the signed-in user the event node (`uaccess`). **Do not give it Nova's
  vendor id** like the keyboard/mouse devices have — a pad nobody recognises
  needs a mapping nobody has.
- **Rumble** = uinput force feedback (`FF_RUMBLE`, 16 effects). A thread per
  pad (`nova-padN-ff`) polls the uinput fd and answers `UI_FF_UPLOAD` /
  `UI_FF_ERASE` (`UI_BEGIN_*` → `UI_END_*` ioctls) and plays `EV_FF`; the
  motors' speeds (playing effects summed, saturating; timed effects expire)
  go to `input::set_rumble_sink` → the Linux Worker → `ControlMsg::Rumble` →
  the Master's existing fan-out (Moonlight 0x010b, Echo 0xE7). `low` =
  strong motor, `high` = weak. **The thread must keep answering**: a game's
  `EVIOCSFF` blocks until it does. SDL changes speed by re-uploading the same
  id while it plays — handled (speeds change, end time kept). Logs: `🎮
  uinput: plugged in virtual Xbox 360 controller #N (inputM)`, `📳 uinput: a
  game is rumbling controller #N`.
- **Controller mouse mode is live on Linux**: `linux/input.rs` gives
  `gamepad_mouse::intercept` first refusal on every pad frame, as Windows
  does; `release_all` (every Deactivate) also calls
  `gamepad_mouse::stop_session` and `gamepad::unplug_all`. The `Worker-side`
  dead-code markers for it are gone.
- **`parse_multi_controller` moved to `input_types.rs`** (verbatim) so both
  platforms parse the pad packet with one function.
- **`uinput.rs`** gained absolute axes with ranges, force-feedback bits,
  `create_with_id`, `sysname()` (`UI_GET_SYSNAME`), and opens `/dev/uinput`
  read-write (FF requests arrive on it).
- **DualSense deliberately not done**: motion, touchpad and light bar need a
  HID device (`/dev/uhid`) and GameStream's pad packet carries none of them —
  Windows offers only the 360 pad too. It becomes worth doing with Sunshine's
  controller-arrival / motion / touchpad packets, on both platforms.
- **Tested:** unit tests (button map, xpad Y inversion, hat, effect
  bookkeeping, packet parse); live as root in WSL and **as root on CI**
  (`uinput devices and gamepads`, `NOVA_REQUIRE_EVDEV=1`): a Moonlight packet
  through `handle_input_packet` plugs a pad whose evdev node reads back
  045e:028e with every button, FF_RUMBLE, the held button, the inverted Y and
  trigger values, udev tags it `ID_INPUT_JOYSTICK` (CI), and a "game"
  uploading, playing, re-uploading, timing out and erasing a rumble effect
  produces exactly the expected reports. **Not yet played with a real game.**
- **Linux Preview release:** a GitHub release whose tag is deliberately not
  `v*` (the CI release job leaves it alone, as with Beta-3), carrying
  `nova-linux-test.tar.gz` + `SHA256SUMS` from `main`'s CI and a note asking
  for `~/.config/nova/nova.log` with any issue.
- **Left for after the first real-world logs:** zero-copy DMA-BUF into NVENC,
  HDR.

## 2026-12-17: **Linux port, Phase 5 — nova.log, the tray icon, start at sign-in, a per-user install** (branch `feat/linux-phase5`, PR #15)

Phase 4 merged as PR #14 (`71b9bc7`). **Phase 4 streamed on real hardware the
same day:** the operator booted the Ubuntu 24.04 live USB with **Secure Boot
off and NVIDIA's proprietary driver installed** and the screen streamed
cleanly. Not captured: the log (so which encoder `auto` chose is inferred —
it probes NVENC first — not read), the ghost sink, and audio. That is why
this phase starts with a log file.

- **`nova.log` (`src/linux/log.rs`, mounted as `crate::debug`).** The host
  writes `data_dir()/nova.log` (`~/.config/nova/nova.log`; `nova-server
  log-path` prints it). Windows' design, for Windows' reason: fds 1 and 2 are
  `dup2`'d onto a pipe (`O_CLOEXEC`, 1 MiB), `nova-log-drain` fills an 8 MB
  backlog, `nova-log-writer` alone touches the file — **no printing thread
  ever waits on the disk**. Redirecting the fds, not `println!`, also catches
  the C++ NVENC shim and FFmpeg in `libnova_vaapi.so`. Differences from
  Windows: every line in the file starts with local `HH:MM:SS.mmm`; output is
  still copied to the old stdout (Nova Host's terminal, or the journal under
  systemd); `flush_log` may ask the pipe `FIONREAD` (Linux does not serialise
  it behind the blocked read, unlike the 2026-11-15 Windows hang). 16 MB
  rotation, 2 generations, file mode 0600. Only the host logs to the file;
  `pin`/`probe`/`browse` print. `linux::main` flushes before exit.
- **Tray (`src/linux/tray.rs`).** A StatusNotifierItem +
  `com.canonical.dbusmenu`, **hand-written on the `zbus` 6 already linked**
  (feature `service` added) — **not `ksni`**: ksni 0.3.9, the newest, is built
  on zbus 5, so it would have compiled a second D-Bus stack. Icon = `nova.ico`'s
  BMP entries decoded at run time (no image crate), a green dot while
  streaming. Menu (ids stable, `Entry`): status line, End Stream (→
  `ControlMsg::EndSession`), Pair Device…, View Log, Open Log Folder, **Start
  Nova When I Sign In** (checkbox = the unit's enable link), Clear Paired
  Devices… (→ `ClearPaired`; refused without a dialog to confirm), Quit
  (`tray::Request::Quit` ends `host::serve`'s select, exit 0). Dialogs:
  zenity, else kdialog. **A client's pairing request opens a PIN dialog**
  (`ControlMsg::OpenPairDialog` → `tray::open_pair_dialog`, one at a time,
  the PIN goes down the same channel as `nova-server pin`); with no display
  or dialog tool it prints the `pin` command, as before. Registers with
  `org.kde.StatusNotifierWatcher` and **re-registers on its NameOwnerChanged**
  (GNOME restarts extensions at every lock). No watcher / no session bus = a
  log line, never a failure. `crate::stats` is now fed by the Linux Worker
  (`session_started` on configure, `sample` once a second, `session_ended`).
- **systemd user unit (`src/linux/service.rs`).** `nova-server service
  install|uninstall|status`; `~/.config/systemd/user/nova.service`,
  `Type=exec`, `ExecStart=` this binary (systemd-quoted), `After=`/`PartOf=`/
  `WantedBy=graphical-session.target`, `Restart=on-failure`,
  **`RestartPreventExitStatus=3`**. **Exit 3 = a host already runs for this
  user** (`service::EXIT_ALREADY_RUNNING`): checked by connecting to
  `pin.sock` *before* the log opens (so a second start never writes into the
  running host's log), with the socket lock as the backstop. The tray toggles
  `enable`/`disable` only — unticking never stops the running host.
- **Per-user install (`packaging/linux/`).** `nova-setup.sh` now also copies
  the bundle to `~/.local/lib/nova` (copy + rename, so a running binary is not
  overwritten in place), links `~/.local/bin/nova-server`, writes **Nova Host,
  Nova Pair, Nova Log, Nova Probe** launchers there (desktop too, except the
  probe) each with `[Desktop Action]`s **View Log** / **Open Log Folder**,
  and asks (default yes) to `service install`, then `try-restart`s the unit
  so re-running setup from a newer bundle **is** the update. New:
  `nova-log.sh` (`--folder`, `--follow`), `nova-uninstall.sh` (keeps
  `~/.config/nova` and the system changes), `nova.png` (the 48 px ICO entry).
  `nova-host.sh`: unit installed ⇒ `systemctl --user start` + `tail -F` the
  log (closing the window leaves Nova running); else foreground, and exit 3 ⇒
  follow the running host's log. No more `nova-host.log` beside the bundle.
- **Tested:** Linux release build warning-free; nova-server 229 unit tests
  (+ the logger's child-process test of fds 1/2 and raw-fd stderr reaching
  the file); `tray_live` on a private `dbus-run-session` bus with a stand-in
  watcher (registration, `IconPixmap`/`ToolTip`/`Menu`, `GetLayout(0,-1,[])`
  children decode as `(ia{sv}av)`, `GetGroupProperties`, a Quit click reaches
  the host); `systemd-analyze verify --user` on the unit; the e2e script now
  checks `nova.log` too; setup → service → uninstall in a scratch `$HOME` with
  stubbed `sudo`/`systemctl`. CI runs `tray_live` + the unit check (new step
  "Tray icon and sign-in unit") and `bash -n` on every bundled script.
- **Not yet seen on a desktop:** the icon in GNOME's AppIndicator extension
  or Plasma, the zenity PIN dialog, the unit starting at a real sign-in.

## 2026-12-17: **Linux port, Phase 4 — NVENC on Linux, the ghost sink, click-to-run helpers** (branch `feat/linux-phase4`, PR #14)

Phase 3 merged as PR #13 (`c540d37`). Three pieces, each tested as far as
this box allows; **none has run on a native Linux desktop yet.**

- **NVENC on Linux through CUDA (v1: shared-memory frames).** `build.rs` now
  compiles the shim's portable half on Linux (`build_linux_nvenc`: NvEncoder,
  NvEncoderCuda, nvenc_session, encode_requests, cuda_driver, the new
  `nvenc_cuda.cpp` and the Linux-only `nvenc_linux.cpp`) straight into
  `nova-server`, with **libstdc++ linked statically** (`cpp_link_stdlib(None)`
  + `static:-bundle=stdc++` from `g++ -print-file-name`). CI fails if
  `libstdc++` appears in `readelf -d`, beside the existing vendor check;
  `libcuda.so.1` / `libnvidia-encode.so.1` stay `dlopen`'d. NEEDED is now
  libpipewire, libopus, libgcc_s, libm, libc and `ld-linux-x86-64.so.2`
  (static libstdc++ pulls the loader in; it is always present).
  - **`NvencCudaPipeline`** (`nvenc_cuda.{h,cpp}`, portable): CUDA context,
    `NvEncoderCuda` + `NvencSession`, and an ARGB path for the Worker — the
    captured frame is copied host→device, then a **hand-written PTX kernel**
    (no nvcc on the dev box; `.target sm_50`, JIT-compiled by the driver via
    `cuModuleLoadData`) scales it bilinearly into the encoder-sized picture
    with black letterbox, optional R/B swap. The picture is held, so a
    duplicate re-encodes it. **Windows' CUDA exports now use the same class**
    (`shim.cpp` `g_cuda`); `nvenc_cuda_smoke` and `hwenc_smoke_nvenc` are
    byte-identical to the Phase 3 baseline, `nvcuda.dll` still not imported.
  - **NVENC does the RGB→YUV conversion, and it is BT.709 limited range** —
    measured, not assumed: colour bars encoded through the ARGB path and
    decoded with PyAV matched BT.709 limited range with **zero error** for
    H.264, HEVC and AV1 (and with the R/B swap). That is exactly what the
    session's VUI says, so no colour-description change was needed. Re-check
    with bars if a driver ever changes it.
  - **`src/linux/nvenc.rs`** — FFI over `nova_nvenc_*` (`nvenc_linux.cpp`);
    the encoder **encodes with the wire frame index** (`next_index`), so RFI,
    LTR acks and repair ranges line up with what the Master sent. A frame
    larger than the buffer is collected again (`nova_nvenc_copy_last`), never
    dropped; a failed encode asks for an IDR.
  - **`RFI_ENABLED` is per encoder now: `encoder::rfi_enabled()`** (Windows:
    the const, unchanged; Linux: true only on the NVENC backend, set by
    `host::choose_backend` before the Master starts). Used by `control.rs`,
    `rtsp.rs` and both lib.rs sites. On NVENC, `queue_repair` goes to the
    shim's RFI → LTR → IDR ladder; `ControlMsg::LtrAck` reaches it; bitrate
    changes are `Reconfigure` in place (no keyframe, unlike VA-API's reopen).
  - **Backend choice:** `[stream] encoder = "auto" | "nvenc" | "vaapi"` (amf /
    qsv map to vaapi). `auto` probes NVENC first. Log: `🎥 Video: … → NVENC on
    <GPU> … losses repaired by reference invalidation`. `probe` prints an
    `✅ NVENC:` or `➖ NVENC:` line; a missing `libnova_vaapi.so` is only fatal
    (exit 2) when NVENC is unavailable too. Capture offers DMA-BUF only to
    VA-API (`Capture::start(.., allow_dmabuf)`); NVENC takes shm for v1.
  - **Verified on the RTX 5070 through WSL** (`/usr/lib/wsl/lib` exposes
    `libcuda.so.1` + `libnvidia-encode.so.1`): ignored test
    `nvenc_linux_smoke` (`LD_LIBRARY_PATH=/usr/lib/wsl/lib`) scales a
    2560x1440 frame to 1080p and passes H.264, HEVC and AV1 — keyframe first,
    a loss **repaired by RFI** without a keyframe, in-place reconfigure, an
    oversized frame collected, no DKIF. A real desktop needs NVIDIA's driver,
    which a Secure Boot live USB usually cannot load.
  - **Next for NVENC:** zero-copy (import the portal's DMA-BUF into CUDA),
    HDR, and a native-desktop run.
- **PipeWire ghost sink (`src/linux/audio.rs`).** With `host_audio = false`
  (Moonlight's default) the audio thread creates a `support.null-audio-sink`
  node `nova_ghost_sink` on its own connection (`object.linger = false`, so
  it dies with Nova), sets the session manager's `default` metadata key
  `default.configured.audio.sink` to it (previous value saved to
  `data_dir()/audio_default_before_stream`), captures **the ghost's monitor
  by name** (`target.object`), and restores the previous value at session
  end. `heal_default_output()` runs at host start and restores a leftover
  after a crash. No session manager ⇒ a warning and the old behaviour (host
  keeps playing). Logs: `🔇 Audio: the host's speakers are muted …`, `🔊
  Audio: the host's default output is back`. **Tested against a real
  PipeWire + WirePlumber** (unpacked into a user dir in WSL, no sudo): the
  ignored test `ghost_sink_live` checks the swap, that WirePlumber's
  effective `default.audio.sink` follows it, Opus packets from the monitor,
  the restore, the crash heal and `host_audio = true`. **CI runs it** in a new
  Linux step (pipewire + wireplumber under `dbus-run-session`).
- **Click-to-run bundle helpers** (`nova-server/packaging/linux/`, packed by
  `package_linux_test.sh`): `nova-setup.sh` (installs missing libva2 /
  libva-drm2 / mesa-va-drivers / intel-media-va-driver / zenity via apt,
  prints the command on dnf/pacman/zypper; installs the uinput rule + module;
  adds **Nova Host**, **Nova Pair** (zenity PIN dialog) and **Nova Probe**
  `.desktop` launchers to the app grid and the desktop, marked trusted; runs
  the probe), `nova-host.sh`, `nova-pair.sh`, `nova-probe.sh`,
  `nova-term.sh` (each script reopens itself in the desktop's terminal when
  started without one), and `Nova Setup.desktop` (`Exec=sh -c … %k`, launch
  verified with `gio launch` from a path with a space). README-test.txt leads
  with "the quick way": extract, right-click `nova-setup.sh` → *Run as a
  Program* (GNOME Files does not launch `.desktop` files from a folder).

## 2026-12-17: **Linux CONFIRMED ON REAL HARDWARE** — the test bundle streamed from an Ubuntu 24.04 live USB

The CI-built `nova-linux-test.tar.gz` (branch `feat/nvenc-split`, glibc 2.39
floor) ran end to end on the dev box booted from an **Ubuntu 24.04.5 LTS
Desktop live USB** (GNOME, Ubuntu's default desktop), Ryzen 7 9800X3D with the
**Radeon iGPU enabled in the BIOS**. Operator-confirmed:

| Piece | Result |
|---|---|
| VA-API encode, AMD `radeonsi` on `renderD129` | ✅ H.264 + HEVC probed and streaming (no AV1: this iGPU has no AV1 encoder) |
| ScreenCast portal **v5** | ✅ approved once; the `restore_token` was saved and reused |
| PipeWire audio capture → Opus | ✅ |
| `/dev/uinput` keyboard + mouse | ✅ after `60-nova-uinput.rules` + `udevadm control --reload` / `trigger` |
| Pairing via `nova-server pin <PIN>` | ✅ |
| Live stream | ✅ "worked great" |

- **The live ISO lacks three runtime packages** that a normal install usually
  has: `libva2`, `libva-drm2`, `mesa-va-drivers`. `test-probe.sh` named all
  three (its per-line `ldd` / VA-API hints) and after `sudo apt install` of
  them `libnova_vaapi.so` resolved cleanly. Documented in the bundle README
  and the repo README's Linux section; **not** worked around by bundling them
  (the `.so` must stay linked to the system libva and the system's driver).
- **Still unproven on hardware:** Intel (`iHD`), KDE Plasma, AV1 on Linux,
  which capture path the session negotiated (DMA-BUF LINEAR vs shm — the log
  says; not captured this time), and anything NVIDIA on a native desktop (the
  5070 ran under nouveau, which has no encode; NVENC-on-Linux landed in
  Phase 4 above and has run only through WSL).

## 2026-12-17 (evening): **Linux port, Phase 3 — the `shim.cpp` NVENC split (Windows first) + a Linux test bundle** (branch `feat/nvenc-split`)

Phase 2 merged as PR #12 (`eb8ed25`). **The NVENC session no longer knows
where its pictures come from.** Everything Nova decides about an NVENC
session moved out of `shim.cpp`, verbatim (same settings, same log lines),
into files that compile on Linux too:

- **`shim/nvenc_session.{h,cpp}` — `NvencSession`**: Sunshine's recipe, the
  DPB tiers (`dpb_depth_for_geometry`), the intra-refresh tiers, LTR, AQ and
  preset, the RFI → LTR → IDR ladder (`RepairWithoutKeyframe`,
  `RetireReferencesNewerThanLtr`), per-frame picture parameters, HDR SEI,
  `Reconfigure`. It talks to the SDK's device-agnostic **`NvEncoder` base
  class** and owns the adapter. `kNovaVbvFrames` (4) lives here; AMF/QSV read
  it through shim.cpp's `kVbvFrames`.
- **`shim/encode_requests.{h,cpp}` (`nova::`)**: the forced-IDR flag, the
  repair queue (`QueueRepair` / `DrainRepairQueue(alreadyIdr, ladder)`), the
  fallback-IDR counter and the last-encoded / last-IDR indices, shared by
  NVENC, AMF and QSV. AMF/QSV drain with **no ladder**, which is how they get
  "every repair is an IDR" (the 250 ms repair gate is unchanged).
- **Two input adapters, both thin**: `NvEncoderD3D11` (capture path,
  unchanged) and the new **`shim/NvEncoder/NvEncoderCuda.{h,cpp}`** (pitched
  device memory in a CUDA context, host or device uploads). **CUDA is never
  linked**: `shim/cuda_driver.{h,cpp}` loads `nvcuda.dll` / `libcuda.so.1`
  at run time and declares the dozen driver-API entry points it uses. On
  Linux `NvEncoder.cpp::LoadNvEncApi` now `dlopen`s `libnvidia-encode.so.1`
  (Windows path byte-identical; still delay-loaded). CI also fails if
  `nova_shim.dll` ever imports `nvcuda.dll`.
- **shim.cpp** keeps the D3D11 conversion, `InitEncoder` (builds
  `NvEncoderD3D11` + `NvencSession`, registers the bench recon texture through
  a callback), `EncodeFrame` (convert → `Encode` → `DeliverNvencPackets`) and
  every export, same names and signatures. New exports: `NvencCudaAvailable`,
  `OpenNvencCuda`, `NvencCudaEncodeHostFrame`, `CloseNvencCuda`;
  `ReconfigureBitrate`, `RequestIdrFrame`, `QueueRepair` and the recovery
  queries work on whichever adapter is open (only one session at a time).
- **Verified on the RTX 5070**: `hwenc_smoke_nvenc` output is **byte-identical**
  to the pre-split baseline (every IDR/P size, first bytes, AV1 probe) and its
  log differs only in the PID; `encode_bench` passes with every size,
  PSNR and convergence figure identical to the baseline (its timing tables
  were not comparable: the installed host was streaming on the same NVENC);
  new ignored test **`nvenc_cuda_smoke`** passes H.264/HEVC/HEVC HDR10/AV1
  from host NV12/P010 (keyframe first, IDR on demand, a frame-100 loss
  **repaired by RFI** through the CUDA adapter, reconfigure, no DKIF;
  2.6-2.7 ms/frame upload + encode). The portable files pass
  `g++ -fsyntax-only` on Linux. Guardrails untouched: P1, AQ off,
  `intra_refresh = true`, `StaticRefine::MAX_FULL_RATE = 60`.
- **Not yet done:** a Linux NVENC Worker backend (CUDA import of the portal's
  DMA-BUF, `RFI_ENABLED` per backend), and building the shim's portable half
  on Linux at all — `build.rs` still builds nothing off Windows.

**A Master race CI found on this branch (fixed, shared Windows + Linux code).**
An Echo session could be granted, its path open, and **zero frames** reach the
client: `media_supervisor` drops frames until it learns the client's video
target and then refuses to open the stream on a P-frame, and both opening IDRs
(the encoder's first frame, the one after the config hold) go out within a
frame or two — a client whose first ping lands later had both dropped, and
under an infinite GOP nothing ever opened the stream. Real clients re-request
keyframes, which hid it. `OpeningIdr` (lib.rs) now asks the Worker for an IDR
whenever it drops a P-frame for want of one, at most every 250 ms (log:
`🔑 Master: the client's stream has no opening IDR yet`). On Windows this can
add one IDR at a Moonlight session's start.

**Linux test bundle.** `.github/scripts/package_linux_test.sh` assembles
`nova-linux-test.tar.gz` (nova-server, libnova_vaapi.so, `test-probe.sh`,
`60-nova-uinput.rules`, README, `BUILD-INFO.txt` with the glibc floor and
NEEDED lists, SHA256SUMS); the CI Linux job builds it on **ubuntu-24.04
(glibc 2.39 floor)** and uploads artifact `nova-linux-test`. **Do not build
the bundle in the dev box's WSL** — it is Ubuntu 26.04 (glibc 2.43).
`nova-server/packaging/linux/test-probe.sh` is POSIX sh (dash-tested):
bundle, `ldd` per binary with per-distro package hints, render nodes and their
kernel driver, VA-API drivers, then `nova-server probe` as PASS/FAIL lines;
exit codes mirror `probe` (0 READY, 1 test pattern, 2 cannot run). On the dev
box, Linux VA-API needs the **Radeon iGPU enabled** — nouveau has no encode
and NVENC-on-Linux is not wired yet.

## 2026-12-17 (later): **Linux port, Phase 2 — a real Worker: portal capture, VA-API, uinput, PipeWire audio** (branch `feat/linux-phase2`)

**Superseded the same day: Phase 2 ran on real hardware (AMD radeonsi, GNOME,
Ubuntu 24.04.5 live USB) — see the top Linux section.** As written at the time:
Phase 1 merged as PR #11 (`4c74086`). **Nothing in this phase has run on
real Linux hardware**: there is still no Linux box, WSL has no `/dev/dri`, no
portal and no uinput access. What is proven is that it builds warning-free,
its unit tests pass (nova-server 221 on Linux), `libnova_vaapi.so` loads and
passes its ABI check, the host falls back to the test pattern by itself when
hardware is missing (CI asserts it), and Windows is untouched (249 tests, the
NVENC delay-load intact). Treat the first run on a KDE/GNOME machine with an
AMD or Intel GPU as the real test; `nova-server probe` is where to start.

- **`fake_worker.rs` became `linux/worker.rs`** (`git mv`): `Backend::
  {TestPattern, Vaapi}`, chosen once by `host::choose_backend()` before the
  Master starts. `NOVA_CAPTURE=test-pattern` forces the pattern; **any**
  failure (no library, no render node, no H.264 encoder, no portal, the
  permission dialog declined) falls back to it, so a host always comes up.
  The Vaapi session streams black until capture is live, then runs the real
  `QosController`, `StaticRefine` and `StillKeyframe` from lib.rs (their
  `Worker-side` markers are gone, with those on `EncoderConfig`, the bitrate
  atomics and `qos.rs`).
- **`linux/portal.rs`** (zbus 6, tokio, no futures crate): ScreenCast
  `CreateSession → SelectSources → Start → OpenPipeWireRemote`, one monitor,
  embedded cursor when offered, `persist_mode = 2` with the `restore_token`
  saved to `data_dir()/screencast_restore_token`. The first run with no
  token asks **interactively at host start** (the dialog appears on the
  Linux desktop, 120 s); later starts are silent. Request paths are
  predicted and subscribed before the call, as the portal docs require.
- **`linux/capture.rs`** (pipewire 0.10, thread `nova-pw-video`): offers
  DMA-BUF **LINEAR only** (the one modifier every driver both exports and
  imports) and shm BGRx/BGRA/RGBx/RGBA as the fallback. A DMA-BUF buffer is
  held until the last `Arc<Frame>` drops and is then re-queued through the
  PipeWire loop's channel; shm frames are copied and re-queued at once.
- **`nova-server/vaapi/`** — `nova_vaapi.{c,h}` + `exports.map` + `build.sh`
  (pinned FFmpeg 7.1.6, checksum-verified, configured with only the
  h264/hevc/av1 VA-API encoders, linked statically into the `.so`). The C
  ABI is 9 `nova_vaapi_*` functions (ABI 1); FFmpeg's symbols are hidden.
  `probe` reads `vaQueryConfigEntrypoints` per codec plus VPP (scaling /
  RGB→NV12 on the GPU). **`linux/vaapi.rs` dlopens it**: `$NOVA_VAAPI_LIB`
  → beside the exe → `../lib/nova/` → the bare name; the render node is
  `$NOVA_RENDER_NODE` or the `/dev/dri/renderD*` with the most codecs.
  `nova-server`'s own NEEDED: libpipewire, libopus, libgcc_s, libm, libc —
  **never libva/libcuda/libnvidia-encode** (CI). The `.so` NEEDS only
  libva, libva-drm, libm, libc and the loader, and CI checks its exports.
- **Repairs are IDR-only, as with AMF/QSV**: `linux/encoder.rs`'s `IdrGate`
  defers a repair landing within 250 ms of the last IDR (never drops it;
  forced IDRs are never delayed; the first IDR does not start the clock).
  FFmpeg's VA-API encoders emit rate control only with IDRs, so **a bitrate
  change reopens the encoder (= an IDR)**: `BitratePolicy` applies a cut at
  once and holds a raise until an IDR is due anyway or 10 s have passed.
  `RFI_ENABLED` stays false.
- **Codec ceiling is now runtime on Linux**: `encoder::codec_mode_ceiling()`
  (Windows: the const `0x1301`, unchanged) is an atomic set from the probed
  GPU (`0x1` always, `0x100` HEVC, `0x1000` AV1). `/serverinfo` uses it, and
  `echo/session.rs` grants an Echo codec only inside it. **SDR only** on
  Linux for now (`hdr = false` in every grant).
- **Input (`linux/uinput.rs`, `keymap.rs`, `input.rs`)**: three uinput
  devices — keyboard, relative mouse (hi-res wheel), absolute pointer
  (0..65535, a tablet, not a touchscreen) — created lazily on the first
  packet. VK → evdev table in `keymap.rs`. Pads and touch are dropped with
  one log line each (gamepad is the next input step). Access needs
  `nova-server/packaging/linux/60-nova-uinput.rules` (`uaccess`).
- **Audio (`linux/audio.rs`, thread `nova-pw-audio`)**: PipeWire
  `stream.capture.sink` monitor of the default output, F32 48 kHz stereo →
  the same Opus settings as Windows → `MediaMsg::AudioFrame`. Unlike
  Windows there is **no ghost sink**: the host keeps playing out loud.
- **`nova-server probe`** reports library / GPU / portal / uinput. Exit 0 =
  hardware mode available, 1 = test pattern, 2 = the library is missing or
  its ABI check failed.
- **CI (Linux job)** adds `libopus-dev`, builds `libnova_vaapi.so` (the
  FFmpeg build is cached — the one cache in the workflow, allowed because
  this job produces no release artifact), checks its NEEDED + exports, runs
  `probe` (exit 1 expected), creates the real uinput devices when the runner
  has `/dev/uinput`, and the e2e script asserts the test-pattern fallback.
- **WSL tip:** the Windows checkout is CRLF, so run `.github/scripts/*`
  through `tr -d '\r'` first; WSL has no `ffmpeg` binary for the decode step.

**Next (Phase 3):** run it on real KDE/GNOME hardware (AMD + Intel) and fix
what that finds; then uinput gamepads (Xbox/DualSense), a ghost sink for
audio, HDR, the tray/`systemd --user` unit, and NVENC-on-CUDA after the
Windows `shim.cpp` split.

## 2026-12-17: **Linux port, Phase 1 — the real Master runs on Linux, fed by a test-pattern Worker** (branch `feat/linux-phase1`)

Phase 0 (below) merged as PR #10. Phase 1 runs the **same Master code** the
Windows service runs — `start_master_network`, `session_watcher`,
`control_supervisor`, `media_supervisor`, pairing, RTSP, ENet control, RTP,
mDNS, Echo RPC — in one Linux process, joined to an in-process **fake Worker**
over the real Unix-socket IPC (not `tokio::io::duplex`: the point was to prove
the transport too). **Windows behaviour is unchanged**: the Master items were
un-gated, not rewritten, and every Windows test and the delay-load check pass.

- **The crate-wide Linux `allow(dead_code)` is gone.** What the Linux Worker
  still owes is marked item by item with
  `#[cfg_attr(target_os = "linux", allow(dead_code))] // Worker-side: …` —
  **grep that string for the Linux Worker's to-do list**, and delete each
  marker as the real capture/encode Worker starts calling the item. The
  `readelf -d` CI gate now checks a ~10 MB binary that links the whole
  protocol core (NEEDED: libgcc_s, libm, libc only).
- **`src/linux/host.rs`** (Master + PIN socket + Worker adoption),
  **`src/linux/fake_worker.rs`** (`WorkerReady` → `WorkerCapabilities`,
  honours `ConfigureStart`/`RequestIdr`/`InvalidateRefFrames`/
  `SetDisplayMode`/`Deactivate`, injects input through the Linux input twin),
  **`src/linux/test_pattern.rs`** (a hand-written H.264 Constrained Baseline
  encoder: grey I_16x16 background + a bouncing block of I_PCM tiles, P_Skip
  elsewhere — no codec library, decodes in FFmpeg with `-xerror`).
- **Shared pieces moved, re-exported in place:** `audio_tx.rs`
  (`AudioTxState`, AES-CBC), `input_types::is_gamepad_packet`,
  `ipc::WorkerStream` (NamedPipeServer / UnixStream), `config::data_dir()`
  (Windows: exe dir, unchanged; Linux: `$NOVA_DATA_DIR` → `$XDG_CONFIG_HOME/nova`
  → `~/.config/nova`, mode 0700 — pairing's store lives there too).
- **Linux offers H.264 SDR only** until a real encoder exists:
  `encoder::CODEC_MODE_CEILING` is `0x1301` on Windows, `0x0001` on Linux, and
  `echo/session.rs validate` grants H.264 SDR whatever an Echo client asks.
  Linux drops the input-helper channel (no secure desktop) and has no mic
  passthrough yet.
- **CLI:** `nova-server` (host), `nova-server pin <PIN> [NAME]` (answers a
  pairing request through `$XDG_RUNTIME_DIR/nova/pin.sock`, peer-UID checked —
  the Linux stand-in for the tray PIN dialog), `nova-server browse [secs]`
  (mDNS check for `_nvstream` + `_echo`), `--version`, `--help`. SIGINT/SIGTERM
  stop cleanly and release UPnP mappings.
- **CI end to end** (`.github/scripts/linux_e2e.sh`, Linux job): starts the
  host, sees both mDNS records, pairs `echo-client` through the PIN socket,
  streams an Echo session (`echo-client stream --dump`), runs a stdlib-only
  Moonlight-protocol client (`gamestream_smoke.py`: HTTPS serverinfo, launch,
  full RTSP, RTP reassembly — first frame IDR with index 1, ≥80% of frames),
  decodes both dumps with `ffmpeg -xerror` (`check_test_pattern.py`: the block
  is there and moves), then SIGTERM. `echo-client stream` gained `--dump`.

**Next (Phase 2):** the real Worker — portal/PipeWire capture into the VA-API
(`libnova_vaapi.so`, dlopen'd) encoder, removing the `Worker-side` markers as
it goes; then uinput, PipeWire audio, tray/systemd.

## 2026-12-16 (late): **Linux port, Phase 0 — the protocol core builds and tests on Linux** (branch `feat/linux-phase0`)

**Decisions (operator, 2026-12-16):** VA-API through a minimal FFmpeg
(VA-API encoders only) inside a `dlopen`'d `libnova_vaapi.so`, behind the
shim's `NovaHwEncoder` seam (IDR-only repairs under the existing 250 ms gate);
NVENC on Linux via CUDA after the `shim.cpp` NVENC split is done **on Windows
first**; KDE Plasma + GNOME (Wayland, portal capture) first, gamescope/SteamOS
later via KMS; ONE process on Linux (Master tasks + Worker thread), with only a
small `CAP_SYS_ADMIN` `nova-kms` helper passing DMA-BUFs over `SCM_RIGHTS`.
No Linux test box yet, so **the bar is CI on `ubuntu-24.04`**.

**What Phase 0 did:** pairing, RTSP, ENet control, RTP + FEC, QoS, Echo, UPnP
and IPC now compile and pass their tests on Linux (190 tests). Windows
behaviour is unchanged (same 267 test functions, delay-load check intact). The layout, which
`nova-server/src/linux/mod.rs` documents in full:
- **Neutral types moved out, re-exported in place:** `encoder_state.rs`
  (Codec, EncoderConfig, bitrate/congestion/storm atomics, AV1 offer),
  `input_types.rs` (ControllerInput, MouseButton), `tray_types.rs` (TrayCmd,
  TrayAction); `DEFAULT_BUG_REPOSITORY` now lives in `config.rs`. Every
  `crate::encoder::X` / `input::X` / `tray::X` path is unchanged on Windows.
- **Linux twins at the same crate path** (`#[path]` in `lib.rs`):
  `src/linux/{encoder,input,tray,wol,mic}.rs`, stubs today. **Linux
  `RFI_ENABLED` is `false`** (VA-API has none; must become per-backend when
  NVENC-on-CUDA arrives).
- **Mostly-neutral files gated item by item:** `app_launcher.rs`, `rtp.rs`
  (send-thread priority), `ipc.rs`, `lib.rs` (the Master/Worker/`run()` loops
  are `#[cfg(windows)]`; StaticRefine, StillKeyframe, SendDropLog,
  detach-grace, frame-deadline logic and their tests stay portable). Linux has
  a crate-level `allow(dead_code)` **until the Linux Master calls the core —
  remove it then.**
- **`ipc.rs` Unix transport:** sockets in `$XDG_RUNTIME_DIR/nova`
  (fallback `<tmp>/nova-<uid>`), adopted only if a real dir, owned by us,
  mode `0700`; peer UID checked on every accept (`SO_PEERCRED`); one Master
  per dir by `flock` (stale sockets reclaimed safely, a live Master never
  stolen — no probe connection). `send_*`/`recv_*` were already generic.
- **Build:** `windows`, `vigem-client`, `tray-icon`, `audiopus` are
  `cfg(windows)` deps; Linux adds only `libc` (already in the lockfile).
  `build.rs` builds nothing off Windows. The Linux binary prints that it has
  nothing to host and exits 1 (`--version` exits 0).
- **CI `linux` job** (independent of the release): installs the PipeWire, DRM,
  VA-API, libclang and cmake headers for later phases, runs
  `cargo test -p nova-core -p nova-server`, builds release, and **fails if
  `readelf -d` shows `libnvidia-encode`, `libcuda` or `libva*` as NEEDED**:
  the Linux twin of the NVENC delay-load rule. Vendor runtimes are `dlopen`'d.
- **Local Linux checks:** WSL Ubuntu on the dev box has rustup (no sudo); use
  `CARGO_TARGET_DIR=$HOME/nova-linux-target` and `cargo +1.96.0` against the
  `/mnt/c` checkout.

**Next (Phase 1):** run the Master on Linux with a fake test-pattern Worker
joined by `tokio::io::duplex`, to prove pairing/mDNS/RTSP/Echo end to end.

## 2026-12-16 (later): **AMD AMF + Intel VPL encoders** (AMF CONFIRMED on hardware, VPL awaiting hardware) + **Nova 2.0 is back on**

**Status first.** Nova 2.0 (multi-seat concurrent Windows sessions with
VirtualHere USB isolation) is back on, alongside the longer-term Sovereign OS /
Aetherion work. **The repo split below is ON HOLD** until Beta-2 has been tested
on the Xbox and multi-vendor GPU support has shipped. The checklist is approved;
do not start it early.

**Both follow-up gaps closed (2026-12-16, `ddf3c55`, merged to `main` as `0fde6d3`): AV1 is
advertised only when the encoder GPU is probed and can encode it, and AMF/QSV
repair keyframes are rate-limited. NVENC verified by the smoke test; the AMF/QSV
halves are compile- and logic-verified only (the Radeon iGPU stays disabled, no
Intel GPU).** Details in the two "Limits" bullets below.

**SHIPPED as GitHub Release `Beta-3` (2026-12-16, Latest), built from `main`
`0fde6d3` (PR #9 merge; branch deleted).** Tag deliberately NOT `v*`, so the
CI release job leaves the hand-written notes and checksums alone. Assets:
`Nova_Setup.exe` (Inno Setup 7, `ISCC /Odist\beta-3 /FNova_Setup nova.iss`,
SHA-256 `246249472aefdc42b7a7c5244c909147e4510b09d7d161fef5880d2bd4f13663`),
`echo-android-v0.1.apk` (byte-identical to Beta-2's; no Android change since
`a7c4e90`; SHA-256 `d1bafa34717d5bbecc01bc8957d528aaac804c120fdff5a340352dfde77134f2`)
and `SHA256SUMS.txt`; staging copy in `dist/beta-3/` (gitignored). The notes
carry no hardware-coverage disclaimers by the operator's choice and point users
at the tray's **Report an Issue…** instead, so **the honest coverage record
lives here, not in the notes**: VPL has never run on hardware, and the AMF/QSV
repair gate + H.264 two-reference fix are not hardware-measured. **Deployed
live on the dev box** the same evening (`deploy.ps1 -SkipBuild`; previous pair
kept as `*.hotpatch-20261216-204541`): `🎛️ Encoder GPU: … RTX 5070`,
`🎞️ AV1 probe (NVENC): the encoder GPU encodes AV1`, Master `av1=true` →
`AV1 is now offered (0x1301)`. The Radeon iGPU is visible with its AMF runtime
and `auto` still picks NVENC. Multi-vendor has shipped, so the remaining gate
on the repo split is the Beta-2 Xbox test.

**What landed (`464c4cf`; merged to `main` via PR #9, released as Beta-3; deployed to the dev box, running `auto` = NVENC):** `[stream] encoder =
"auto" | "nvenc" | "amf" | "qsv"` (default `auto`). **The NVENC path is
unchanged** (preset, AQ, intra-refresh tiering, LTR/RFI, `StaticRefine`); the
smoke test below re-runs it as the control.

- **`nova_shim.dll` delay-loads `nvEncodeAPI64.dll`** (`/DELAYLOAD` +
  `delayimp.lib`). Before this, Nova could not START on a PC without an
  NVIDIA driver. `NvencRuntimeAvailable()` (LoadLibraryEx from System32) guards
  every NVENC entry, because a missing delay-loaded DLL raises an SEH exception
  that `/EHsc` cannot catch (`InitEncoder` returns -30). **Rule: never add a
  static import of a vendor runtime to the shim.** CI checks this with dumpbin,
  and the CI NVENC stub is gone (the test executables now start with no GPU
  runtime at all).
- **`src/gpu.rs` picks the adapter before the ONE D3D11 device is created**
  (`WgcCapturer::create_d3d11_device` → `gpu::encoder_adapter()`). Capture and
  encode share that device, so the backend is decided when the adapter is chosen;
  `Encoder::new` then reads the device's vendor (0x10DE / 0x1002 / 0x8086).
  `auto` = adapter 0 if its runtime is installed, else NVIDIA → AMD → Intel. An
  explicit preference that cannot be met falls back to `auto` and logs why.
  Logs: `🖥️ GPU i …`, `🎛️ Encoder GPU: …`. Adapter 0 keeps the original
  device-creation call byte for byte. Cross-adapter capture works: WGC delivers
  on any device, and DDA already copies through the CPU.
- **Shim:** the colour conversion is shared, split out of `InitColorConversion`
  and `EncodeFrame` into `SetConversionGeometry`, `InitConversionPipeline` and
  `ConvertFrameIntoEncoderInput` (code moved, not changed). AMF and QSV live
  behind `hwenc.h`'s `NovaHwEncoder` (`amf_encoder.cpp`, `vpl_encoder.cpp`) and
  the exports `OpenHwEncoder`, `HwEncodeFrame`, `HwReconfigureBitrate`,
  `CleanupHwEncoder` and `HwEncoderRuntimeAvailable`. Both new backends use CBR
  with a 4-frame VBV and no filler, an infinite GOP, one reference, an
  intra-refresh sweep about every 2.5 s, BT.709 limited range for SDR and
  BT.2020 PQ full range with mastering-display and CLL metadata for HDR10, and
  IDR on demand.
- **AMF:** vendored MIT headers (`shim/third_party/amf`, v1.5.3), with
  `amfrt64.dll` loaded at run time. Input is wrapped zero-copy with
  `CreateSurfaceFromDX11Native`, using ULTRA_LOW_LATENCY usage.
- **VPL:** the libvpl 2.17 dispatcher is compiled from source by `build.rs` (no
  Intel SDK needed) and finds the GPU runtime itself. Input goes through
  `ImportFrameSurface` (API 2.10+), with `WriteIVFHeaders` OFF for AV1 (the
  same IVF trap as NVENC AV1, 2026-07-11). Older Media-SDK-only iGPUs are refused
  with a log line.
- **Limits, stated honestly:**
  - AMF and QSV have no RFI or LTR, so every repair is an IDR (`DrainRepairQueue`
    falls through, and the IDR fallback is still charged as congestion).
    **Closed 2026-12-16 — repair IDRs are rate-limited** in `HwEncodeFrame`:
    a QUEUED repair arriving within `kHwRepairIdrMinGapMs` (250 ms = the storm
    gate's 4/s) of the previous IDR is deferred, never dropped — it stays in the
    queue, later reports merge into it, ranges the next IDR supersedes are
    dropped as stale. **Only the repair queue is gated**; `g_force_idr`
    (session start, rebinds, explicit client keyframe requests — already
    storm-gated in the Master — and the Master's mandatory IDR after a config
    hold) is never delayed, since some of those follow frames the client never
    received. The session's first IDR does not start the clock. Logs: `⏳ AMF:
    repair keyframe deferred`, `🔑 AMF: deferred repair keyframe sent … after N
    frame(s)`. NVENC's `EncodeFrame` is untouched.
    **The intra-refresh sweep stays Echo-only on AMF/QSV**, the NVENC rule of
    2026-10-12 (Moonlight asks for an IDR on every loss; the sweep only paints
    a line). Audit found one real misconfiguration: **AMF H.264's
    `IntraRefreshNumMBsPerSlot` needs `MaxOfReferenceFrames > 1`** (AMD's
    H.264 API doc), so with one reference the sweep was accepted and never ran
    — H.264 now uses 2 references when the sweep is on. Both backends now log
    the sweep the session ACCEPTED (AMF `GetProperty`, VPL `GetVideoParam`)
    instead of repeating the request. AMF AV1 stripes are documented only as
    "how many stripes in a frame": kept at one per 64-px row, i.e. a ~0.3 s
    cycle at 4K120, faster than NVENC's 2.5 s; untuned without AV1-capable VCN.
  - **AV1 is advertised only when probed — closed 2026-12-16.** Shim export
    `ProbeEncodeCodec(backend, device, codec)` opens a throwaway session:
    NVENC `nvEncGetEncodeGUIDs`, AMF `CreateComponent` + a 720p ULL `Init`,
    VPL `MFXVideoENCODE_Query`. The **Worker** probes its encoder device
    (`encoder::probe_av1_encode`) and reports `av1_encode` as a trailing byte on
    `ControlMsg::WorkerCapabilities` (absent = false); the **Master** stores it
    (`encoder::set_av1_encode_supported`). `0x1301` is now a CEILING:
    `/serverinfo` serves `encoder::advertised_codec_modes(0x1301)`, RTSP
    DESCRIBE emits `a=rtpmap:98 AV1/90000` only when supported (Sunshine
    parity), and an Echo AV1 request is granted HEVC (clients build their
    decoder from the grant). **Unknown = not offered**, so a client asking
    before the Worker reports gets HEVC. The monolithic `run()` probes its own
    device. Logs: `🎞️ AV1 probe (NVENC): …`, `🎞️ AV1 is now offered …`,
    `🧩 Master: worker capabilities — … av1=true`. The smoke test asserts the
    probe agrees with whether the AV1 session actually opened (RTX 5070:
    `Some(true)`, opened).
  - **AMF is confirmed on real hardware** (2026-12-16, Ryzen 7 9800X3D Radeon
    iGPU, 2 CUs, Adrenalin 32.0.21045, `amfrt64` v1.4.37). Smoke test at
    1080p120: H.264 5.4 ms, HEVC 5.2 ms, HEVC HDR10 6.0 ms per frame; AV1 is
    `AMF_CODEC_NOT_SUPPORTED` on this iGPU. **Live:** an Echo/Xbox 4K120 HEVC
    HDR10 session at ~67 Mbps ran with zero stalls and zero errors, but peaked at
    **~50-55 fps** under motion (the iGPU's 4K encode cost, est. 18-20 ms/frame).
    Recommend up to **4K60 / 1440p120** on this class of iGPU. Cross-adapter
    capture worked: the VDD desktop was captured by WGC on the AMD device.
    Removing `encoder = "amf"` put `auto` back on the RTX 5070
    (`🎛️ Encoder GPU: system default adapter ("NVENC" …)`).
  - **Intel VPL has not run on hardware** — no Intel GPU on the dev box.
- **Smoke test** (ignored, release build): `cargo test -p nova-server --release
  --lib --locked hwenc_smoke -- --ignored --nocapture --test-threads=1` runs
  `hwenc_smoke_{nvenc,amf,qsv}`. Each encodes H.264, HEVC, HEVC HDR10 and AV1 at
  1080p120, then checks the first-frame keyframe, an IDR on demand at frame 60,
  a reconfigure, and no `DKIF` in AV1; it also checks the AV1 probe against the
  AV1 open and, on AMF/QSV only, that a repair queued at frame 62 is deferred
  and lands as the IDR on frame 64 after a 300 ms pause. **NVENC passes on the
  RTX 5070** (re-run 2026-12-16 after the probe/gate change: P1, AQ off, the IR
  tiers and every codec unchanged).

## 2026-12-16: **The still-screen keyframe needs real motion** (deployed, Xbox test owed) + **the repo split (now on hold, see above)**

**Symptom:** on a 4K120 HDR10 Echo/Xbox session the picture periodically
went soft, "as if the signal got weak", then sharpened again. **Measured
(nova.log, 8.5 h session):** 472 keyframes, **465 of them `🧊` still-screen
keyframes**, most exactly 10 s (`MIN_GAP`) apart; the Xbox requested none and
the session had ~8 repairs. Each trigger was a 1-3 KB real frame (a clock tick,
a tray animation), each keyframe ~222 KB, which is softer than the picture
`StaticRefine` had converged, so every one showed as a pulse.

**Fix (`StillKeyframe`, lib.rs):** the keyframe is armed by encoded bytes of
REAL (non-duplicate) frames since the last keyframe reaching `MOTION_BUDGETS`
(20) frame budgets (~1.6 MB at 4K120/75 Mbps): a window drag or game motion,
never a clock, a caret or a cursor wiggle. `content_changed` now only restarts
the 1 s still clock; `real_frame_encoded` (called from the send path for
non-IDR, non-duplicate frames) does the arming. `STILL_FOR`, `MIN_GAP`,
encoder settings and `StaticRefine` are unchanged. Test:
`small_changes_do_not_arm_the_still_keyframe`. **Expect** a handful of `🧊`
per session, each one second after motion stops, not one every 10 s.
**Signature to recognise:** `🧊` lines at a steady 10 s cadence with
`🎞 Encoder output` at ~10-30 Kbps between them.

**Roadmap: Nova and Echo become separate repositories** (on hold, see the section above). Echo's clients
(`echo-xbox` + `xbox/`, `echo-android` + `android/`) move to their own repo so
the Microsoft Store package builds from a tree that contains no host code,
service, drivers or SYSTEM-level components, and so the host can grow toward
Nova 2.0's multi-seat sessions without touching what the Store certified.
Shared crates (`nova-core`, `echo-client`) must be consumable from both sides
(published or git dependency, pinned) before the move; the wire protocol stays
versioned in `nova-core`. Until the split lands, the rules in this file still
apply to the whole workspace (`cargo check --workspace` after changing
`echo-client`'s public structs).

## 2026-12-10: **NVENC preset and AQ benchmark** (branch `tune/nvenc-quality`)

`[stream] nvenc_preset` (1-7), `nvenc_aq` (off/spatial/temporal/both) and
`nvenc_aq_strength` now exist; **the defaults (P1, AQ off) are the encoder Nova
always had.** Both capture loops apply them (`🎛️ Encoder tuning:`), and the RC
log line names the real preset and AQ. Measured by `src/encode_bench.rs` (an
ignored test; it scores NVENC's reconstructed frames, so no decoder is needed)
at the Xbox settings, 4K120 HEVC Main10 HDR10, 83,488 Kbps, on an idle RTX 5070:

| | encode ms (mean / max), busy content | budget 8.33 | quality vs P1 |
|---|---|---|---|
| P1, AQ off | 6.3 / 6.8 | ok | baseline |
| P2 | 8.4 / 10.0 | 48% of frames over | same |
| P3, P4 | 8.7 / 10.7 | every frame over | 0.3-1.5 dB WORSE |
| P1 + spatial AQ | 5.9-7.5 / 8.2 | ok, no margin | sky +7-8 dB, HDR +2, shadow +0.7-3; 1-px text -2.2 dB under rate pressure |
| temporal AQ | as AQ off | | no measurable effect |

- **Higher presets are out**: under ultra-low-latency tuning they buy nothing
  and break the 120 fps budget. Stay on P1.
- **Spatial AQ is a real trade, so it is opt-in.** It also stops still screens
  from converging: duplicates sit at ~5 KB instead of <1 KB, so every still
  episode hits `StaticRefine`'s full-rate cap and the keep-alive costs ~200
  Kbps instead of ~20. No visible shimmer (0.01-0.03% of samples move by one
  code value per duplicate).
- **The intra-refresh sweep does not block still-screen convergence**: its first
  wave starts ~300 frames after a keyframe (then one ~92 KB frame per cycle).
  The production `🔍 Still screen: refinement capped` lines are real desktop
  content still refining at frame 30 (16-23 KB), not the sweep, so
  `StaticRefine::MAX_FULL_RATE` is now **60** (half a second at 120 fps).
  `intra_refresh` stays true.

## 2026-11-15: **NVIDIA driver installed mid-run + the Master that would not die** (fixed + deployed)

- **Driver swap under a running Worker.** Installing NVIDIA 32.0.16.2124 while
  a Worker ran left it holding the OLD user-mode NVENC library: every later
  `nvEncOpenEncodeSessionEx` failed `NV_ENC_ERR_NO_ENCODE_DEVICE` (1), so
  every Echo session was "up" with zero frames (Xbox: `fed 0`, no `📊 RTP/s`).
  The shim now records the status (`LastInitEncoderStatus`); `encoder.rs`
  sets `nvenc_driver_replaced()` only for status 1 **in a process that opened
  NVENC successfully before** (so a box with genuinely broken NVENC cannot
  restart-loop), and the Worker loop exits on it (`🔁 NVENC reports no encode
  device …`) so the service spawns a fresh Worker and the Master replays the
  session. **Not yet seen live** — it needs a driver install to trigger.
- **Stopping the service left the old Master alive**, still holding UDP 47999,
  so the next Master's Moonlight control port silently failed to bind (deploy.ps1
  had been masking it with `[WARN] … still alive - force-terminating`). The stop
  path now shuts the tokio runtime down with a bound (`shutdown_timeout(3s)`),
  logs each stage (`🛑 Service stop: …`), and ends the process with
  `debug::exit_hard` (TerminateProcess, no DLL detach). A starting Master also
  ends every other nova-server.exe before binding anything (`🧹 Service start:
  ended leftover Nova process(es)`) — but that net never runs after a tray
  **Quit**, which left a Master running in the background until reboot.
  **The real cause (found the same day): `flush_log` hung forever.** It
  `PeekNamedPipe`d the log pipe's read end while `nova-log-drain` sat in a
  synchronous `ReadFile` on the same handle; Windows serialises synchronous
  I/O per handle, so the peek waited for a read that only returns when
  something else is logged — and on the way out nothing is. TerminateProcess
  was never reached (no line after `ending the Master process` ever appeared).
  `flush_log` now reads counters the drain thread publishes
  (`drain_parked`, `drain_reads`) and never touches the pipe. Verified: stop →
  zero nova-server processes within ms. **Rule: never issue I/O on a handle
  another thread is blocked reading synchronously.** `exit_hard` additionally
  logs and falls back to `taskkill /PID self` should TerminateProcess ever return.
- **The shortcut after a Quit (`de3b3d8`).** The desktop/Start-menu shortcut is a
  BARE launch (no flags), which ran the legacy monolithic host: UDP stream ports
  bound, pairing/RTSP/Echo RPC never opened — clients saw the PC and could not
  connect, re-pairing changed nothing. A bare launch now starts `NovaService`
  when installed and exits (`service::request_service_start`); only a box
  without the service runs standalone. The one formerly-flagless service spawn
  carries `--from-service` (stripped before clap) so it cannot loop.
  **Rule: every service-spawned command line must carry a flag.**

## 2026-11-09: **BLACK MONITOR AT BOOT — the VDD was enabled on the sign-in screen** (fixed + deployed) and **Wake-on-LAN**

**Symptom:** after a shutdown, the PC booted with the physical monitor black;
connecting from Echo "released" it. **Measured cause (nova.log, every error-5
boot since 2026-10-16):** `ensure_enabled_at_boot`'s once-per-boot devnode
cycle enabled the VDD **pre-login**. Enabling it makes Windows re-apply the CCD
database entry for the {physical + VDD} display set — headless whenever a
stream's teardown could not overwrite it (a shutdown mid-stream reaches
teardown on the secure shutdown desktop: `restore_topology failed (error 5)`).
On the sign-in screen the repair is impossible: `SetDisplayConfig` is error 5
there for every identity, and the follow-up disable failed with
`ERROR_INVALID_DATA` (issued while the driver was still starting) while the log
still claimed `hardware-disabled at boot`. Logon screen on an invisible 4K
monitor, nobody able to sign in locally. Invisible on boots where someone
signed in fast — the post-login Worker's orphan heal fixed it.

**Fix (`virtual_display.rs`):** (1) on the secure desktop the boot cycle is
**not done** — it only refreshes MttVDD's mode table, which every stream's cold
enable does anyway; (2) a devnode found enabled there (power cut mid-stream) is
**parked** — PnP disable IS allowed on the secure desktop (the shutdown-time
disable always worked) — with `park_devnode` retrying 6x500 ms; (3)
`boot_heal_pending` makes both loops finish the CCD/mode repair the moment the
input desktop is positively `Default` (`interactive_desktop_confirmed`, not
merely "not secure"). Logs: `🕶️ Sign-in screen is up — skipping the boot VDD
cycle`, `🩹 … parking it`, `🖥️ Signed in — finishing the display repair`.
**Rule: never touch the VDD devnode's enable state, or SetDisplayConfig, on the
secure desktop except to PARK it.** A PRESHUTDOWN *display repair* was
considered and rejected: the user session is logged off before services get
PRESHUTDOWN, so the desktop is already the secure one by then; the teardown's
devnode disable is what makes the next boot safe, and it works there.
**2026-12-10 (branch `release/0.1.6.0`):** the service now accepts PRESHUTDOWN
for the PARK alone. After `stop_host`, on an OS shutdown only (never a plain
stop), `VirtualDisplay::park_at_system_shutdown` disables a devnode the Worker
teardown never reached (crash, kill, lost `WM_ENDSESSION` race), from SYSTEM,
with no CCD call. Normally one status query; log `🩹 Shutdown: the VDD devnode
is still enabled`. The boot-time park above stays as the net behind it.

**Wake-on-LAN (`wol.rs`, `echo-client/src/wol.rs`):** the host publishes its
LAN adapter's real MAC — Echo `_echo._tcp` TXT `mac=`, and `_nvstream` TXT +
`/serverinfo <mac>` (both carried the placeholder `00:11:22:33:44:55` until
now, so Moonlight's own WoL never worked either) — resolved via
`GetAdaptersAddresses` for the adapter carrying `usable_local_ip` (dev box:
Ethernet, Realtek 2.5GbE, `30:56:0F:44:51:E5`). The Master arms the NIC once per
start (`Set-NetAdapterPowerManagement -WakeOnMagicPacket Enabled -NoRestart`,
`powercfg /deviceenablewake`), reports the vendor shut-down WoL property and
Fast Startup, and changes neither. Log: `⏰ Wake-on-LAN: …`. Clients persist the
MAC with the host card and send the magic packet (limited + /24 subnet
broadcast, UDP 9 and 7, 3 bursts) from an OFFLINE card — Xbox
`HANDOFF_ECHO_XBOX.md` §23.

**Rule learned the hard way: never `Command::output()` in the Master.** It
waits for EOF on the child's stdout/stderr pipes, those handles are
inheritable, and the service spawns Workers with handle inheritance ON (that is
how the SYSTEM token reaches them) — a Worker spawned at the same moment keeps
the pipe open, and `output()` returns only when that Worker exits. The first
WoL check's verdict surfaced at the next service stop. Use `.status()` with
`Stdio::null()` and pass results through a file (as `wol.rs` does).

## 2026-10-28: **SILENT XBOX DRIFT — LTR off for Echo; still-screen keyframe built** (deployed, test RUNNING)

A 4K120 HDR10 Echo/Xbox session showed grey/white/tan blocks and minutes-old
pictures in wrong colours that the intra sweep could not clean, over ~1.1M
frames with **zero loss reports, zero decoder errors, zero host repairs**. The
keyframe forced by tray *Start Recording* cleared everything at once. Prime
suspect: the console's D3D11VA decoder mis-resolving long-term references
(numRefL0=2 lets ordinary P-frames predict from an LTR, and each re-mark every
60 frames carries the damage on). Three `[echo]` flags in `nova.toml`, Echo
sessions only, applied per session in `apply_configure_start`:

- `long_term_refs` (default **false**) → shim `SetLtrAllowed`; off also
  restores `numRefL0 = 1`, i.e. the pre-`7b8d25a` reference structure.
  Moonlight is unchanged. Cost: an Echo loss at 4K repairs by IDR, not LTR.
- `still_keyframe` (default **false** until the LTR test has run alone) →
  `StillKeyframe` in `run_worker`: one IDR after the picture is still 1 s,
  only if content changed since the last IDR, ≥10 s after any IDR. Log `🧊`.
  **2026-12-16: "changed" now means ≥20 frame budgets of real-frame bytes** —
  a clock tick re-armed it every 10 s for whole sessions (see that section).
- `intra_refresh` (default true) → gates `set_intra_refresh_allowed`.

Log line per session: `🧪 Echo integrity: …`. **Test order:** multi-hour
Echo sessions with LTR off and no still keyframe; blotches never appearing
convicts LTR. Then `still_keyframe = true` as the permanent net. Only then
consider `intra_refresh = false`.

**2026-10-29: LTR-off result = zero blotches. `still_keyframe` now defaults to
true.** Same day, a "pulsing" 4K120 Xbox session: the console's 50 ms
FrameQueue overflowed ~1/s under full 120 fps load (6-frame
`invalidated` ranges; §18.3 in the Xbox handoff), each one a forced IDR
(6 ≥ DPB 5), and every fallback IDR was charged as congestion — bitrate
39.5 → ~5 Mbps over a healthy LAN, so each repair IDR was a 25 KB smear.
Fix: echo-client labels a range made only of local overflow
(`RepairRequest::Invalidate { local }` → RPC `cause: "overflow"`), carried
through `ControlMsg::InvalidateRefFrames { local }` (trailing byte; absent =
charged) to shim `QueueRepair(…, charge)`, whose fallback no longer counts
toward `TakeRepairIdrFallbacks`. Any transit loss merged into the range
keeps it charged. Log: `invalidated frames N-M (client queue overflow —
bitrate untouched)`. The overflow itself is still the open §18.3 item.

**2026-10-29: scheduling priority (`src/priority.rs`, deployed + verified).**
A launching game (Rockstar launcher) starved Nova on a still desktop: one
encode 103 ms, Worker→Master pipe blocked 204 ms, the RTP send thread dropped
106 frames over 7.4 s, client RTT 10→104 ms. Nova ran at NORMAL on CPU and
GPU. Now (Sunshine parity): `raise_gpu_priority` in `create_d3d11_device` —
`D3DKMTSetProcessSchedulingPriorityClass` **HIGH, never REALTIME** (NVIDIA +
HAGS can freeze the encoder at REALTIME; resolved from gdi32 at runtime) and
`IDXGIDevice::SetGPUThreadPriority(7)`; `set_streaming(live)` = HIGH CPU
priority class while streaming, NORMAL otherwise, polled from `run_worker`,
monolithic `run()` and the Master's `session_watcher`. Logs: `🚀 GPU
priority: process high, capture/encode thread 7`, `🚀 CPU priority class →
HIGH (stream live)`.

## 2026-10-14: **A LOG LINE FROZE THE STREAM** — non-blocking logger (live-verified)

Moonlight/Xbox 4K120 froze ~20 s at a time, every ~40 s, while the EA app
downloaded a game at ~1.2 Gbps. CPU, NIC, NVENC and LAN ping were all fine.
**Cause, measured:** the download outran the SSD (ADATA LEGEND 860 out of fast
cache: 40–75 MB/s, queue ~10), `\Cache\Dirty Pages` crossed the dirty-page
threshold, and Windows **throttled every buffered file write on the machine**
until the lazy writer caught up. Nova's `println!` was a synchronous `WriteFile`
to the log from the hot path — `📊 RTP/s` inside the Master's RTP send thread,
`🎞 Encoder output` in the Worker loop, `ShimLog` on the encode thread — so the
NIC sent **0.00 MB/s** for every window.

- **`debug.rs`:** stdout/stderr → an anonymous pipe → `nova-log-drain`
  (memory backlog, 8 MB cap, overflow counted and reported) → `nova-log-writer`,
  the only thread that touches the file; it also owns rotation. The banner says
  `Mode  non-blocking (pipe → nova-log-writer)`; `DIRECT` means the fallback
  (pipe creation failed) and log writes can stall the stream again.
- **`shim.cpp InitShimLogHandle`:** the shim writes into the same pipe instead
  of opening `nova.log` itself (`InitShimLog(path)` remains the fallback).
- **Exit/panic flush:** `process::exit` kills the logger threads, so the binary
  exits via `debug::exit` and a panic hook calls `flush_log` (bounded, 2 s).
  **New exits must use `debug::exit`**, or their last lines are lost.
- **Silent frame drops are now logged:** when `RtpSender::send_frame` refuses a
  frame (send thread `MAX_FRAMES_IN_FLIGHT` behind), the Master used to drop it
  with no trace. `SendDropLog` logs `⚠️ Master: RTP send thread is 3 frames
  behind` once, a heartbeat every 30 s, and `✅ … backlog cleared — N frame(s)
  dropped` at the end. Check for it when the client asks for keyframes with no
  visible reason.
- Verified live: during the same throttle windows Nova kept sending ~0.48 MB/s,
  and the Xbox made 0 keyframe requests in 161 s (previously 2–5 per minute).

**Signature to recognise:** a multi-second hole in the per-second lines of
BOTH logs with no `⏱️ Capture slot stalled`. **Diagnose with an in-memory
sampler** (Get-Counter into a list, print at the end): any tool that writes a
file while it samples freezes too and hides the evidence.

## 2026-10-12: **KEYFRAME STORMS + THE SWEEP LINE** (branch `fix/moonlight-keyframe-storm`, built + tested, NOT yet deployed)

Diagnosed from a 3.5 h Moonlight/Xbox 4K120 HEVC/HDR10 session. Two faults, one fix each:

- **Keyframe storm.** ~8 min after the pad went idle the client asked for an
  IDR on *every frame* (120/s) for ~1.5 h — 245,089 IDRs vs 170 P-frames.
  moonlight-xbox returns `DR_NEED_IDR` whenever FFmpeg rejects a packet, so a
  wedged decoder (console/TV idling its display) turns each keyframe into the
  next request. Every request was also charged as congestion → the bitrate
  walked to the **1 Mbps floor**, and the per-request log lines rotated the
  16 MB Master log every ~11 min, erasing how the storm began. Fix
  (`control.rs` `idr_storm_gate` / `tick_idr_storm`): ≥10 mid-stream requests
  in 1 s = storm → keyframes throttled to 4/s (deferred, never dropped), at
  most 3 bitrate cuts per storm, one log line at start / every 30 s / at end.
  Warmup and single repairs are untouched. The Master brackets each storm
  with `ControlMsg::KeyframeStorm { active }` (IPC tag 25); QoS snapshots the
  bitrate + failure memory at the start (reaching back ≤4 s past the opening
  request's ordinary cut) and **restores both in one step** when it ends —
  `⏫ Congestion: keyframe storm over — bitrate restored` in `nova.log`.
- **Scripts:** `build.ps1` runs on Windows PowerShell 5.1 (it used a ternary,
  non-ASCII text, and splatted `--release` one character at a time).
  `deploy.ps1` keeps the newest 3 backup pairs (`-KeepBackups N`), pruning
  only after the new pair is hash-verified, and `-Rollback` now orders by the
  stamp in the name (Copy-Item preserves LastWriteTime = build time).
- **The line travelling down the picture** was the intra-refresh sweep, ON for
  every shallow-DPB (4K) session since 2026-09-21. That decision came from an
  *Echo* artefact; Moonlight requests an IDR on every loss and the repair
  retry covers a lost one. `ConfigureStart.echo_session` (new IPC byte) →
  `SetIntraRefreshAllowed` → sweep only for Echo. `[IR]` logs the reason.

## Current Phase (2026-10-07, evening): **AUDIO TO THE TV, SDR DASHBOARD, ONE REPAIR PER STALL**

**All live-confirmed the same evening** — host deployed, Xbox and Android
sideloaded. Measured: the Pixel now acks (`[LTR] armed recovery … acked=1578`,
both LTR repairs landed without a keyframe) and Xbox sessions open with zero
invalidations. **Both follow-ups landed later that night and are LIVE: the Xbox microphone
(`9e76959`, libopus static in the exe, `HANDOFF_ECHO_XBOX.md` §16) and Android
HDR10 (`45d35d7`). Host-side change in this file's territory: `echo/session.rs`
`validate` now grants `hdr` for HEVC only -- the grant used to echo `hdr: true`
for AV1/H.264 streams the Worker encodes SDR.**

**`[hdr] sdr_white_nits` (2026-10-09, LIVE).** An HDR client sees the desktop
at the VDD's "SDR content brightness", which was Windows' 80-160 nits and read
as dark on the Pixel and the TV. `refresh_sdr_white_level` now SETS it from
config (default **280 = slider 50**, chosen by eye on both; `nits = 80 + 4 x
slider`; 0 = leave Windows alone) whenever the VDD is in Advanced Color, then
reads it back -- the read-back, not the request, is what the shim converts
with, so WGC and DDA still agree if Windows ignores it. The setter is
`DisplayConfigSetDeviceInfo` type `0xFFFFFFEE` (undocumented, absent from
`windows` 0.58, what Settings' slider sends). Live: `🔆 SDR content brightness
on \\.\DISPLAY11 set to 280 nits (slider 50)` then `SDR white level … 280 nits`.

### "Something keeps forcing Steam Streaming Speakers" — it was Nova, twice over

1. **The hijacker was `audio.rs`'s own 1 Hz watchdog.** In client-only mode it
   re-asserted the ghost sink on ANY drift, so an operator picking an output in
   Sound settings snapped back within a second. `judge_drift` now tells the two
   kinds of drift apart by what existed when the stream began: an endpoint that
   **appeared mid-stream** (the late-HDMI case the watchdog was built for) is
   still overridden; one that **already existed** is a choice, and capture
   rebinds onto it (`SendExit::OperatorChoseOutput`) and follows the default for
   the rest of the stream. **VB-CABLE is never followed** — it is the Echo mic's
   path, the same rule as `kGhostSinkNames` (shim export
   `EndpointIsVirtualCable`). Every override now logs *which* device and *why*.
   The pre-stream endpoint still restores at session end, unchanged.
2. **No sink choice could ever have reached the TV: the Xbox client had no
   audio renderer** (handoff §5, milestone 5, "not started"). Added
   `GameAudio` (Xbox): FFmpeg's native Opus decoder → XAudio2, pulled one
   `echo_poll_audio` step per finished 20 ms buffer. FFmpeg, not the Windows
   Opus MFT, because nothing proves the console exposes the MFT; `build-ffmpeg.ps1`
   now enables `opus` + swresample (`opus_decoder_deps`), and the package ships
   `swresample-5.dll`. Diagnostics panel line: `audio ...`.

### Repairs are decided on the ENCODE thread (shim `QueueRepair`)

`InvalidateRefFrames` ran on the thread that received the request and widened
the range to `g_lastEncodedFrameIndex` as read then — a frame mid-encode escaped
and became a reference for the "recovery" frame. Now `encoder::queue_repair`
only records the range; `EncodeFrame` drains it (`DrainRepairQueue`) and walks
RFI → LTR → IDR there. The fallback-IDR congestion signal moved to
`Encoder::encode_frame` (`TakeRepairIdrFallbacks`). Same pass: **a range ending
before the most recent IDR is dropped** (`repair … ignored — the IDR at frame N
already replaced those pictures`) and one straddling it is clipped.

### The start-of-stream burst on the Xbox was the CLIENT's frame queue

Every 4K120 session opened with `invalidated 2-2`, `3-3`, `4-4` → three 4K IDRs.
The decoder stalls warming up on the opening IDR, the 50 ms `FrameQueue`
overflows, and each overflow evicted ONE frame and stayed full — one
invalidation per arriving frame, while the P-frames behind each evicted one were
still fed to the decoder. `FrameQueue::push` now evicts the head **and every
frame that depended on it**, up to a queued keyframe, and reports the whole range
once. Mid-stream the same cascade showed as `138797`, `138800`, `138803`.

### The dashboard is SDR; HDR is engaged only while streaming (Xbox)

Startup asks for SDR; the HDR toggle only records the preference;
`BeginStream`'s existing retry path engages HDR; `RestoreSdrAfterStream` hands
it back on leave/end/error. Costs one HDMI mode switch at each end of a stream,
which is the trade the operator chose.

### Android acks were never missing from the code — the APK was stale

The phone ran a build from 2026-08-24; acks landed 2026-09-06 in shared
`run_receiver`. `echo-android` had also stopped compiling (`StreamOptions.hdr`,
added for Xbox HDR). Fixed; `app-debug.apk` rebuilt. **Rule: after changing
`echo-client`'s public structs, run `cargo check --workspace`** — it compiles
`echo-android` on the host and would have caught this; per-crate builds of the
crate being worked on (`-p echo-xbox`) do not.

### Pruned

`encoder::rfi_supported`/`ltr_active` and the shim's `LtrActive` export (dead —
the Master builds the SDP and never probes); `ArmLtrRecovery` is no longer
exported (only the encode thread arms LTR now); `gamepad_mouse::is_active` is
test-only. The host builds with zero warnings.

---

## Previous Phase (2026-10-07): **ECHO XBOX STREAMS 4K120 HDR10** — and Tier 1 finally fired, and was broken

Three things landed, all live-confirmed by the operator. Full record:
`HANDOFF_ECHO_XBOX.md` §14 (the cause is §14.8). Polish and bug-zapping is next.

### Host: LTR recovery must retire newer references (`b18ffad`) — THIS file's territory

The first time Tier 1 fired (Xbox 4K, then the Pixel at 1080p seven times in a
day), `ltrUseFrameBitmap` constrained only the recovery frame: NVENC kept the
lost/withheld frames as short-term references and the next frame predicted
from them. FFmpeg substitutes mid-grey for a missing reference (MediaCodec
smears), the client sees contiguous frames and **never asks again**, and each
later LTR mark snapshots the damage so no intra sweep can clean it.
`RetireReferencesNewerThanLtr` (shim.cpp) now invalidates every DPB frame newer
than the chosen LTR, plus the newer LTR slot, on the encode thread right before
the recovery encode; refusal ⇒ that frame becomes an IDR. Log line:
`[LTR] retired N newer reference(s) in A-B before recovering against frame X`.
**Signature to recognise:** damage right after `[LTR] … repaired without a
keyframe` followed by client SILENCE.

### Installer ships the relay (`14fef21`)

A full reinstall left Echo with "no relay": the relay had only ever been
hand-deployed. `Nova.iss` now ships `nova-relay.exe` + `install-relay.ps1`,
which registers `NovaEchoRelay` and fills `[echo.signaling] url`/pin in
`nova.toml` **only when blank**. The relay key is deliberately not shipped.

### Xbox HDR10: the console's `IsSmpte2084Supported` "true" is not byte 1

Every Echo HDR search failed because the console writes a non-canonical true
and Echo compared it with C++ `true`; Moonlight/Kodi compare two OS values and
never see it. Found by a per-row predicate table, after `hevcPlayback`, Game
app type, request timing and two theories from a second opinion had all been
tried. Rule: **never compare an OS-written WinRT bool against a literal.** The
Xbox client also now rebuilds a renderer whose GPU device was lost, and refuses
to send HDR to a console whose output is not actually HDR.

---

## Previous Phase (2026-09-21): **INTRA REFRESH IS TIERED BY DPB DEPTH** — and
the capture-slot stall finally named its culprit

Two changes, both live on the dev box, both from reading logs rather than
theorising. The stall finding is in the Open section below and **corrects a
guess this file had been carrying**; the intra-refresh change is here.

### `kEnableIntraRefresh` is gone — the sweep now follows the DPB

The constant is replaced by a per-session decision made in `InitEncoder`,
immediately beside `g_refFramesInDpb`, because the two must never disagree:

```cpp
g_intraRefreshActive = (g_refFramesInDpb <= kShallowDpbForIntraRefresh); // 8
```

- **Shallow DPB — 5 at 4K, 8 for AV1 → sweep ON.** The safety net is back.
- **Deep DPB — 12, or 16 with `allow_level6_dpb` → sweep OFF.** Unchanged, and
  for the unchanged reason: RFI demonstrably services ~68% of repairs there with
  a P-frame, so the sweep would only cost picture.

`[IR]` now logs the reasoning, so a session says which tier it chose and why:

```
[IR] h264: requested=OFF ... - DPB 16 is the deep tier, so the rolling sweep is not needed (RFI repairs with a P-frame)
[IR] hevc: requested=ON  ... - DPB 5 is the shallow tier, so the rolling sweep is the repair path of last resort
```

**This is not a revert of 2026-08-23.** That decision turned the sweep off on
1440p evidence and explicitly named the condition that would bring it back —
"the DPB drops back to 5 (4K) AND the IDR fallback proves insufficient". That
condition came true and was measured; the fix honours the condition rather than
the conclusion, which is why it is a tier and not a flag flip.

**What it was diagnosed from, because the symptom is worth recognising.** The
operator reported a small stuck artefact on a 4K120 HEVC Echo session that never
healed and that **appeared to travel with a window being dragged**. That last
detail is the whole diagnosis: it is CLIENT-side decode damage, and motion
compensation drags it along because the encoder predicts the moving window FROM
the region that is damaged on the client. The host was never at fault — its
`🎞️ frame N plaintext NALs` were complete throughout, and the session dropped
zero frames.

**Why 4K specifically could not self-heal:** 4 keyframe requests and 7
invalidations in a whole session, against the ~198 requests/session that make
RFI sufficient at 1440p. A 5-frame DPB only spans 5 frames of invalidation, so
most 4K damage cannot be repaired by re-pointing a reference at all, and under
an infinite GOP nothing else ever rewrites those macroblocks.

**The generalisable rule:** an artefact that moves WITH dragged content is
client-side decode damage. One fixed in screen space is the encoder. Check the
plaintext-NAL line first — it logs before sealing, so it says what the host
actually emitted (cf. the 2026-08-19 honest-NAL-logging fix).

**The cost, stated honestly:** a band of intra macroblocks on every frame, which
under CBR is paid for by the content around it — visible on crisp UI edges as a
faint sweeping line, one pass every ~2.5 s at 120 fps. It is a safety net, not a
quality feature. It remains wrong to enable it to "improve" a picture.

### `WgcCapturer` could serve a stale frame for a whole session

`try_get_frame`'s in-place pool `Recreate` updated `self.width`/`self.height`
but left `self.last_frame` at the OLD size. `cache_frame` only ever *allocates*
when `last_frame` is `None`, so the next `CopyResource` ran against mismatched
dimensions — which **D3D11 drops silently**, a debug-layer error and no HRESULT.
The cache then never updated again and `cached_texture()` served the last
pre-resize frame for the rest of the session. `rebind` had always cleared it for
exactly this reason; the in-place path had not. Reached whenever the display
re-modes under a live WGC session — i.e. precisely what the hot
`SetDisplayMode` added on 2026-09-07 now does.

---

## Previous Phase (2026-09-07): **THE XBOX PORT IS LIVE** — and it took three
host-side changes, all small

**`HANDOFF_ECHO_XBOX.md` is the authority for the client.** What follows is only
the part that lives in this file's territory: the host.

The console now discovers Nova over mDNS, pairs with a PIN, and streams
**3840x2160@60 HEVC onto a headless virtual display** with mouse, keyboard and
controller reaching the PC. Two of the three host changes below were needed; the
third turned out not to be, and that is worth as much as the ones that were.

### The IDD/4K story: the host already did this, the CLIENT was asking wrongly

The operator asked for "Virtual Display Driver logic so Nova spawns a headless
4K monitor". **It was already built and already working.** Two facts settled it
without touching the driver:

1. **`app_launcher::uses_virtual_display` early-returns `false` for app 1
   (Desktop) BEFORE it consults `headless_for_all_apps`.** So a Desktop session
   always mirrors the physical monitor no matter what `nova.toml` says, and the
   client was asking for app 1. Requesting **app 5 (Virtual Desktop)** — the
   headless one, whose `launch_app` is a deliberate no-op — makes the Worker
   activate the VDD at the requested size, make it primary, and rename the
   monitor. **Zero host changes, no redeploy.**
   *(The "Universal VDD (all apps)" line further down this file is misleading on
   exactly this point. The code disagrees with it. Believe the code.)*
2. **`vdd_settings.xml` already advertises 3840x2160**, and `<g_refresh_rate>`
   carries 60/90/120/144/165/244 which replicate to every resolution.
   `configure_mode` had been logging `✅ vdd_settings.xml already advertises
   3840x2160@120Hz` the whole time. Nothing needed adding.

**The general rule, third instance now: check whether the feature exists before
building it.** See `verify-a-diagnosis-before-implementing-it` in memory.

### `ControlMsg::SetDisplayMode` is no longer a stub — live re-mode, no restart

It used to `println!` "not applied yet (hot format change is not implemented)".
The chain is now real:

`set_display` RPC → `WorkerCommand::SetDisplayMode` → **`apply_hot_display_mode`**
(lib.rs) → **`VirtualDisplay::reconfigure_active`** → `rebind_capture_and_encoder`
→ forced IDR.

Three things about it are load-bearing:

1. **`reconfigure_active` is NOT `activate_for_stream`.** It re-modes in place —
   CCD `force_resolution` plus a read-back — instead of saving topology, cycling
   the devnode and waiting for GDI enumeration. The display already exists; only
   its mode is wrong.
2. **MttVDD reads `vdd_settings.xml` when the devnode starts and never again.**
   So `SetDisplayConfig` can only reach a mode the driver was advertising at that
   moment. `configure_mode` still runs (it makes the mode reachable after the
   *next* start), and **the read-back is what turns "not advertised" into an
   honest error rather than a success that changed nothing** — the same
   false-success family as the 2560x1440 monitor that came back at 1024x768.
3. **`handle_set_display` still refuses this to Moonlight, and must keep doing
   so.** A Moonlight client fixes its decoder at ANNOUNCE and a geometry change
   under it yields a black frame with a green region (live 2026-08-10). The Xbox
   client passes `force` **as a claim about its own decoder**: a Media Foundation
   HEVC MFT answers a resolution change with `MF_E_TRANSFORM_STREAM_CHANGE` and
   renegotiates. Whether `force` is safe is a property of the far end, never of
   the host.

Both `WorkerCommand` dispatch sites in `run_worker` handle it (the `select!` arm
and the `try_recv` drain). The monolithic `run()` does not — it has no command
channel, and Echo RPC needs the Master anyway.

### The client's mid-stream control channel

`Uplink` gained a `control` receiver: JSON envelopes
(`{"command": ..., "params": {...}}`) issued on the **live** control tunnel,
draining through the same `Arc<Mutex<ControlChannel>>` as the IDR repair path.
It rides `handover::UplinkRelay`'s existing slots, so it inherits
**discard-on-gap** — which is the right policy here: a `set_display` issued
across a handover gap asks a session that no longer exists to re-mode a display
it no longer owns.

### The one host lever the Xbox deliberately does NOT use

**`gamepad_mouse.rs` is reachable from Echo** — an Echo pad datagram reaches
`input::handle_input_packet`, whose gamepad arm gives `gamepad_mouse::intercept`
first refusal on every frame. It had never fired only because no Echo client
sent gamepad packets until now.

The Xbox client implements mouse mode **itself** and **swallows the Menu+View
chord** so the host's copy never sees it. That is not duplication for its own
sake: if the chord reached the host, both would toggle on the same press — two
cursor drivers integrating the same stick at double speed, with the host also
swallowing the pad so nothing could turn it off again. **Exactly one
implementation may see the chord.** Client-side also wins on latency: the cursor
motion never crosses the network, only the pixels it moved do. Moonlight clients
still get the host's copy, unchanged.

### What the Xbox port confirmed about this file's open items

- **The capture-slot stall did not reproduce** across the port's sessions.
- **Tier 1 (LTR) is still unexercised.** Nothing needed repairing.
- **Controller mouse mode has now met a physical pad** — but the client's copy,
  not the host's. The host implementation remains untested on real hardware.
- **`⏱️ inject cost` is healthy under a real input load**: `52 datagrams, 19
  applied, last inject 2µs` at 4K60. The injection path is not a bottleneck.

### The diagnostic rule this phase produced

**A client that cannot DECODE what it is sent asks for one keyframe at session
start and then goes silent.** `echo_fill_buffer` keeps delivering, `Submit` keeps
succeeding, and nothing upstream notices. Contrast the Android MediaCodec wedge,
where a client that stops CONSUMING floods the host with keyframe requests.

One request then silence = the decoder is eating frames and producing nothing.
A flood = the client's queue is overflowing. They look identical from the sofa
and opposite in `nova-service.log`. This cost ten blank sessions to learn, with
the host logging `NVENC READY (hevc @ 3840x2160, 39488 Kbps, 120 fps)` and
perfect RTT throughout — the client had asked for a frame rate the console can
display but cannot decode.

---

## Previous Phase (2026-09-06): **STREAM INTEGRITY** — the picture stopped
flashing, and loss recovery stopped costing a keyframe

Four commits, all on `main`, all deployed to the live install. Tier 0 is
live-validated; Tier 1 and controller mouse mode are code-complete and deployed
but **not yet exercised** — the Xbox port is where they get tested.

### The diagnosis everything else came from

A motionless 4K desktop was costing **54 Mbps on the wire**. `enableFillerData`
padded every frame to the full per-frame budget, and Nova re-submits the cached
texture as a duplicate on every slot with no new capture, so a screen that
changed twice a second still paid for full-motion 4K in almost pure padding.
That loaded the link continuously → packet loss → a repair keyframe request
every 33 s → each one emitted under a single-frame VBV (49,466 bytes for 8.3M
pixels, 0.048 bpp) and visibly blocky. **The flash the operator was reporting
was the repair.**

Measured live, same box and session, before → after:

| | before | after |
|---|---|---|
| wire rate, static | 6,759 KB/s (54 Mbps) | **15.2 KB/s** |
| encoder output | 47,883 Kbps flat | 141 Kbps median, 13.9 Mbps peak on motion |
| IDR repair requests | 1 every 33 s | **0 in 68 minutes** |

### Tier 0 — `2bd1b0c` (LIVE-VALIDATED)

- **`kEnableFillerData = false`** (shim.cpp). The dominant fix.
- **`kVbvFrames = 4`** (was an implicit 1). This is what makes the above *safe*:
  filler existed to hide QP oscillation, and a single-frame VBV is the
  configuration that makes that oscillation worst. It also stops keyframes being
  crushed into one frame's budget. **If "pulsing" text ever returns on a still
  image, raise `kVbvFrames` before re-enabling filler.**
- **`static_duplicate_is_due()`** (lib.rs, shared by BOTH capture loops): after
  20 duplicates at full rate, fall back to a 200 ms keep-alive. It throttles
  **cadence, never quality, and never before the picture has converged** — that
  ordering is what keeps Phase 11's static blur from coming back.
- **Repair-IDR insurance** (control.rs): a genuine mid-stream repair arms a
  bounded re-send (+1.5 s, +2.5 s, inside the client's 7 s watchdog), driven from
  `session_watcher`'s 50 ms poll. This fixed a **permanent freeze**: with an
  infinite GOP, intra refresh off and RFI inert, the entire repair path was one
  request answered by one IDR, and losing either froze the stream forever.

### Tier 1 — `7b8d25a` (deployed, NOT yet exercised)

**Long-term references.** "LTR Per Picture" mode, 2 slots inside the *existing*
DPB, marked every `fps/2` frames. Confirmed active on the live GPU:
`[LTR] hevc: cap=7 slot(s), active=YES (2 LTR of 5 DPB slots)`.
`ArmLtrRecovery()` returns 0 when nothing usable is held, so every caller falls
back to exactly the IDR path it had before.

**Both repair sites now read RFI → LTR → IDR.** Each rung costs more than the one
above and each is strictly better than the one below.

**`numRefL0` 1 → 2** on both codecs. `maxNumRefFrames`/`maxNumRefFramesInDPB` are
**untouched** — `numRefL0` sets `num_ref_idx_l0_active` in the slice header, not
`max_dec_frame_buffering` — so the level a stream conforms to is unchanged and
LTR slots come out of the existing budget.

**Echo acknowledgements** — new `nova-core/src/feedback_channel.rs`, tag `0xE6`,
`STREAM_FEEDBACK = 5`, relayed to the Worker as `ControlMsg::LtrAck` (tag 23).
The client watermark is deliberately **stricter than `last_delivered`**: a frame
arriving after a gap reaches the decoder but cannot be decoded, so it is not in
the DPB and not safe to repair against.

**Scope, honestly: this delivers on Echo, not on Moonlight/Xbox.** Moonlight only
accepts a non-IDR resync when it asked for one via `PT_INVALIDATE_REF_FRAMES`,
and the Xbox client sends **zero** of those against 127 IDR requests. Its plain
keyframe requests still get keyframes.

### Controller mouse mode — `bbf5b6c` (deployed, NOT yet tested on a pad)

`src/gamepad_mouse.rs`, beside `touch.rs`. **Start + Select** toggles; right stick
moves the cursor; right trigger = left-click, left trigger = right-click.

Built **host-side deliberately** — every client sends the same
`NV_MULTI_CONTROLLER_PACKET`, so one implementation serves Moonlight anywhere,
Echo, and the Xbox frontend. **The Xbox client will not need to implement it.**

Three rules that are load-bearing, not style:

1. **The pad is NEUTRALISED on both toggle edges, and the chord is swallowed
   until both buttons are released.** Not "ignored" — if forwarding merely
   stopped, the game keeps the last state it was handed, and that state has Start
   held. Games read Start as pause, so mouse mode would open the pause menu going
   in and again coming out.
2. **Cursor motion runs on its own 8 ms thread, never on the packet path.** A
   stick is a velocity, not a position. Moving per packet ties cursor speed to
   the client's packet rate and stalls entirely on a client that only transmits on
   change — which is exactly what a *held* stick looks like.
3. **Sub-pixel remainder is carried between ticks.** `SendInput` moves whole
   pixels, so at 125 Hz anything under 125 px/s rounds to zero and the cursor does
   not move at all — removing precisely the slow, careful movement a stick is
   worst at.

Tunables at the top of the module: `MAX_SPEED_PX_S`, `DEADZONE`,
`RESPONSE_CURVE`, `TRIGGER_THRESHOLD`.

### Open, and what the Xbox port should watch

- **The capture-slot stall — SETTLED 2026-09-21, and the guess here was wrong.**
  The `encode N ms, send N ms` split (`b778d29`) has now named the culprit, and
  it is **the media pipe, not NVENC**. Both stalls of the 2026-09-21 session:
  `encode 4 ms, send 216 ms` and `encode 4 ms, send 8914 ms`. Encode is flat at
  4 ms in both; the entire cost is `send`, which in `lib.rs` is
  `slot_cost - encode_cost` and contains exactly one thing —
  `ipc::send_media(&mut media_pipe, MediaMsg::VideoFrame { .. }).await`, an await
  on the `\\.\pipe\NovaMedia` write to the Master. It is not `RtpSender` (that
  lives in the Master and never blocks the Worker). The old "slowest when it has
  least to do ⇒ NVENC downclock" reading is **superseded** — do not act on it.
  **Both stalls landed on a secure-desktop transition**, the 8.9 s one directly
  after `🔀 Capture backend: WGC → DDA (secure desktop active)` while the Master
  was starting the SYSTEM input helper: the Master stops draining the pipe and
  the Worker blocks behind it. Corroborating, and the reason a stall costs ~1114
  frames of wall time with no wire-index gap: `Media pipe send failed` = 0 and
  RTP `queue full` = 0 for the whole session — the pipeline **blocked, it did
  not shed**. **How to read it next time:** `encode` high ⇒ NVENC/GPU; `send`
  high ⇒ the Master is not draining `NovaMedia`, so look at what the Master was
  doing at that instant (input-helper spawn, backend swap, session change), not
  at rate control.
- ~~Tier 1 has never repaired anything~~ — **superseded 2026-10-07**: Tier 1
  fired for real at 4K and 1080p and had a bug (grey blocks / unhealing blur);
  fixed in `b18ffad`. See the Current Phase section.
- **Mouse mode has never seen a physical controller.** The tests cover the toggle
  state machine and the response curve; the *feel* wants a hand on a stick.
- **Tiers 2–3 are planned but not started**: Echo receiver reports, adaptive FEC
  (today it is fixed 10%, and `min_parity_shards = 2` gives a 1-packet frame 200%
  overhead), QoS with longer memory, and multi-slice frames.
- **`cargo test --workspace --locked` passes** (2026-12-10), `echo-android`
  included; CI (`.github/workflows/release.yml`) runs it on every push and PR.

## Previous Phase (2026-08-20): **ZERO-CONFIG WAN IS LIVE** — streamed to a phone
on 5G with nothing forwarded by hand

The transport story is complete and live-confirmed end to end. `open_path` is a
staged cascade — **LAN rendezvous → relay + STUN punch → a manual WAN endpoint
offered as an extra candidate** — and the host asks the router for its own port
mappings over UPnP, then publishes the public endpoint it gets back in the mDNS
record. Full engineering record: `HANDOFF_ECHO_LANDIRECT.md`.

**The four rules from this phase that are most likely to be broken by accident:**

1. **The transport is classified from the LATCHED PEER, never from which branch
   of the cascade ran.** A relay-signalled punch that landed on a private
   address IS a LAN path — the relay is signalling, not transport. Getting this
   backwards mislabels the fastest path Echo has.
2. **UPnP's SSDP search must bind the host's LAN IP, never `0.0.0.0`.** This box
   has five IPv4 addresses, four of them dead `169.254.x` stubs; a `0.0.0.0`
   bind sent the multicast out one of those and nothing answered — which looks
   exactly like a router with UPnP disabled. Bind `0.0.0.0` → 0 responders;
   bind `10.0.0.205` → the gateway answers. On any multi-homed host this decides
   whether discovery works at all.
3. **Never UPnP-map 48011.** `echo::rpc` drops non-private sources before TLS to
   keep an internet-facing TCP surface off a LocalSystem service. Forwarding it
   opens the door that fence exists to close, and every packet through it would
   be refused anyway. Only the relay's TCP port and the media UDP port are mapped.
4. **`[echo.signaling] url` and `advertise_url` answer different questions.**
   `url` is how *the host* reaches the relay (loopback, for a co-located one);
   `advertise_url` is how *a remote client* reaches it. Setting `url` to the
   public address makes the host depend on NAT hairpinning to talk to a relay on
   its own machine.

**Open edge case for the next session:** swapping networks (Wi-Fi ↔ 5G) during a
suspended/detached session occasionally comes back to a **black screen** until a
full stop and restart. The session survives the change and reconnects — the
picture does not always come back with it. Suspect the decoder/Surface path or a
missing IDR after the path swaps, not the transport: the cascade re-establishes
correctly and the host log shows the new path opening. Start by checking whether
the host sees a keyframe request after the swap and whether `Configure` is
replayed to the returning client.

**Operational note that will bite every deploy (2026-08-24):** stopping the
service drops any live GameStream session, and the Moonlight client reconnects
on its own — a full RTSP handshake and PLAY within seconds of the Master coming
back. The anti-hijack gate then correctly refuses every Echo session
(`⛔ Echo: … asked to start a session while a Moonlight client is streaming —
denied`) and Echo, until this batch, retried in silence for a minute. **After a
deploy, check `nova-service.log` for `⛔ Echo:` beside healthy `📊 RTP/s` before
concluding the client is broken.** There is no end-stream CLI; the tray's "End
Stream" is the only gesture and its menu renders on the *streamed* display, so a
second service restart is the practical lever.

## Echo E9 — **two-way audio + A/V sync** (2026-08-16), live-confirmed

Nova's own client now carries game audio downstream and the phone's microphone
upstream, synchronised. Host-side impact is summarised at the top of this file;
the engineering record is `HANDOFF_ECHO_AUDIO.md`. Nova host work is unchanged
since Phase 16 below.

Final measured audio latency on the reference device: **190 ms** — 60 jitter,
40 track buffer, 20 decoder, ~70 device output stage. Most of that is a hardware
floor, so **video is delayed to meet it** rather than audio hurried; the sync
engine tracks the measurement automatically and is off by default because it
buys sync with input latency.

---

## LAN rendezvous (host half) + the backgrounding batch (2026-08-19)

Five commits. The mDNS fix and the client's lock-screen connect are live-confirmed;
the LAN rendezvous RPC has no caller yet, and the MediaCodec fix has not been run
on a phone.

### `echo/rpc.rs` — the `lan_rendezvous` command (`8837dfa`), **no caller yet**

TCP 48011 exchanges candidates; media still punches UDP. **This is a rendezvous,
not a transport** — `transport.rs`, `session.rs` and `rtp.rs` are untouched, and
nothing about the media path changes. `session::open_path` remains unconditionally
relay-mediated until the client-side staged selector is written, so the host half
is inert in production today. Three pieces of surface came with it:

- **`Origin::{Lan { peer, local }, Tunnel}`** threaded through `dispatch` and
  `serve_connection`. The handler validates an offered candidate against the TCP
  connection's own source IP and against private address space — a candidate that
  does not match where the request actually came from is refused (`lan_only`), so
  a peer cannot name an address it is not speaking from. Capped at
  `MAX_LAN_CANDIDATES = 4`.
- **`PathProber`** so the handler can start a punch without owning the WAN
  machinery; `inert_prober()` is the test double.
- **`punch_toward` takes a `PunchConfig`.** The WAN default blasts for 8 seconds,
  which is the right patience across the internet and absurd on a LAN where the
  answer arrives in one round trip. `lan_punch_config()` fails fast at 1.5 s
  (`LAN_PUNCH_TIMEOUT`) so a failed LAN attempt can abandon and fall through to
  the relay well inside a user's patience.

**Split init, and why it is load-bearing:** the latch cell and the STUN punch
inbox now initialise **unconditionally**, and only STUN gathering, keepalives and
relay publication stay gated behind a configured `[echo.signaling] url`. They used
to share one branch, so a LAN-only install — no relay configured at all — got no
punch inbox and could never have completed a rendezvous.

**Known gap, deliberately deferred:** a relay `offer` is not fingerprint-checked
before punching. Logged for a security hardening pass, not fixed here.

### mDNS advertised `0.0.0.0` on a cold start (`ae0f6ad`) — FIXED, live

**Symptom:** discovery worked one session and not the next, with no pattern.

**Cause:** `get_local_ip()` swallowed a failed `connect` on its probe socket and
returned the string `"0.0.0.0"`. Registration is spawned early (it waits ≤60 s for
the host identity), and on a cold boot it frequently ran before the interface had
an address — so Nova advertised a service at `0.0.0.0`, which the phone dutifully
tried to reach.

**Fix:** `usable_local_ip()` returns `Option<String>` and rejects unspecified and
loopback addresses; `wait_for_local_ip()` polls it for up to `LOCAL_IP_WAIT` (60 s)
before either mDNS record registers. **Both registration sites** — the Master's
`start_master_network` and the monolithic `run()` — and `echo::discovery::spawn`
now resolves the address inside its own task rather than taking one as a parameter,
so there is no way to pass in a stale value. Live: `📡 mDNS broadcaster started for
Nova (Master) on 10.0.0.205`, instant discovery.

**The general rule this is the third instance of:** a network fact read at process
start is a guess. Read it when it is needed, or wait for it.

### Honest NAL logging (`a66a2ae`)

The `📦 frame N` line listed NAL types parsed out of the buffer at the point it is
handed to `RtpSender` — which for an Echo session is **after whole-frame AES-GCM
sealing**, so it was describing ciphertext and printing plausible nonsense. It now
says `NALs=<sealed or not Annex-B>` when the bytes are not Annex-B, and a separate
`🎞️ frame N plaintext NALs:` line logs the real types at the seal site, before
encryption. That is what proved the host's IDRs were always complete
(`["VPS", "SPS", "PPS", "IDR_W_RADL", "OTHER"]`) while the client showed a garbled
or black picture — which moved the search to the client and kept it there.

### Encode suppression — **built, wired, and switched OFF** (`a66a2ae`)

`ENCODE_SUPPRESSION_ENABLED` (lib.rs) is `false`. When true, a client silent for
`ENCODE_SUPPRESS_AFTER` (3 s) causes the Master's `session_watcher` to send
`ControlMsg::PauseEncode { paused: true }` (IPC tag 22) and the Worker to stop
encoding until traffic resumes. **The decision lives in the Master**, like the
detach grace clock and for the same reason: the Worker dies on sign-out and a
Worker-side clock dies with it.

It is off deliberately — it changes what a client sees during exactly the failure
windows currently under investigation, and a diagnostic environment that
second-guesses itself is worthless. Flipping it is a one-const change once the
client resume path is confirmed. It is also the right home for "stop encoding
while the app is backgrounded", which the client currently handles by discarding.

### Echo client: the black screen after backgrounding

Four commits (`26a5240`, `dc5778a`, `5ba0968`, `e87f702`). **Both live-confirmed
on 2026-08-19** — lock-screen connect, and background → resume restoring the
picture. NOT AN ACTIVE ITEM; do not re-propose.

**The failure that mattered, and it is a good lesson.** A `MediaCodec` configured
for a Surface allocates its **output** buffers from that Surface's BufferQueue.
When a `SurfaceView` destroys the Surface the queue is abandoned underneath the
codec: it cannot obtain an output buffer, so it holds the ones it has, so it never
recycles an input buffer either. `dequeueOutputBuffer` returns TRY_AGAIN forever,
`dequeueInputBuffer` returns −1 forever, and **nothing throws**. Both decode loops
spin, alive and consuming nothing.

Two rounds of instrumentation found nothing because there was nothing to catch —
declining to render into a dead Surface removes the *throw* but not the *wedge*,
and `setOutputSurface` on resume reports success onto a codec that is already
stuck. `setSurface(null)` now releases the codec outright, and a Surface arriving
with no codec rebuilds and asks for an IDR. A released codec cannot wedge.

**The host log is what identified it**, and the signature is worth recognising:
198 `🔑 requested a keyframe` in 59 seconds with the tunnel healthy, RTT in single
digits and 60 fps still going out. **That pattern means the client's frame queue is
overflowing on every push** — under an infinite GOP an IDR is the only repair it
knows how to ask for — which means something on the client has stopped consuming.
It is never a network fault, however much it looks like one. A discarding reader
now drains the queue whenever there is no decoder, so a backgrounded app stops
asking.

Also in the batch: `EchoController` is a process-scoped singleton
(`EchoController.of(applicationContext)`) rather than an Activity field, so an
Activity teardown the process survives no longer ends the session — the deliberate
ends are the Stop button and `EchoService.onTaskRemoved`. `nativeRequestIdr` is a
new JNI entry point; like every other call on that bridge, a bad handle is a
**return value** (`false`), never a thrown error.

**Diagnostic honesty note.** Three theories were disproved by measurement in this
batch — a missing Surface callback, the app being frozen (`isFrozen=false`,
`cur=FGS`, standby bucket 5 = EXEMPTED), and the process being killed (same PID
17466 across a 60 s background). None needed `am_kill` logs. The host log answered
what three rounds of client-side speculation could not.

---

## Zero-config LAN discovery + Echo client polish (2026-08-18) — LIVE-CONFIRMED

The phone finds the PC by itself. Host advertises `_echo._tcp`; the Android app
browses, and tapping a result fills the address and the relay pair. Live on the
dev box: discovered as **APEX / 10.0.0.205**, relay auto-filled, paired, streamed.

### `nova-server/src/echo/discovery.rs` — the `_echo._tcp` record

- **A SECOND service type, never extra keys on `_nvstream`.** That record
  advertises port 47989 and describes a GameStream host to every Moonlight
  client on the LAN; Echo is a different protocol on a different port. One
  daemon, two registrations.
- TXT: `txtvers`, `fp` (host cert fingerprint), `name` (COMPUTERNAME), and
  `relay`/`relaypin` — **the relay pair is emitted only when BOTH are set.** A
  URL without its pin is not a usable relay (the pin is what authenticates it),
  so publishing one alone would fill one field and send the user hunting for the
  other. Absent keys let the app say "LAN only" honestly.
- **Registration is spawned, not inline.** The fingerprint comes from
  `pairing::server_identity()`, which a fresh install has not generated yet;
  registering immediately would advertise a blank `fp` and the app would
  helpfully fill its field with the blank. Waits ≤60 s, same as
  `echo::signaling`'s `await_identity`.
- **Both registration sites** — Master (`start_master_network`) and monolithic
  `run()`. Miss the second and a manually-launched host is undiscoverable.
- `ServiceDaemon` has no `Drop` impl and its loop uses `try_recv`, so the daemon
  thread outlives every handle. The pre-existing `_nvstream` record relies on
  this too; it is a fact, not an accident.

**THE SECURITY BOUNDARY — do not erode it.** mDNS is unauthenticated: anything on
the LAN can advertise `_echo._tcp` and claim any fingerprint. `fp` is a *hint
that pre-fills a field*, and the app deliberately **does not** fill Nova's
fingerprint from it — that field is written only by a completed PIN handshake
(phase-3 signature check). The advertised `fp` is used only to label a host
"paired"/"not paired yet" by comparing against what pairing already stored. A
value published here must never let a client skip a check it would otherwise
perform.

### The loopback relay rewrite — `relay_reachable_from`

`[echo.signaling] url` is written from the PC's point of view, so
`https://127.0.0.1:8443/...` is correct *there*. Broadcast to a phone it resolves
to the phone's own loopback: `Connection refused (os error 111)`, live 2026-08-18.
The advertised copy is now rewritten to the host's LAN IP. **Only the
advertisement** — Nova's own signalling client still uses the configured URL
verbatim and keeps its loopback path.

Two measured facts make this sound rather than a guess, and both must stay true:
the relay listens on **`0.0.0.0`** (so the LAN address really answers), and relay
TLS is pinned by **certificate fingerprint** via a custom verifier
(`identity::client_config_pinned`), **never by hostname** — so moving the
authority cannot break the handshake. Echo carries the same rewrite client-side
for hosts that predate this.

### `android/.../HostDiscovery.kt` — why Kotlin, not Rust

`NsdManager`, deliberately, against the instinct to mirror the host's `mdns-sd`.
Receiving multicast on Android needs a `WifiManager.MulticastLock` held across
the browse, so a Rust listener would need a Kotlin dependency anyway and would
still owe Doze and network-change handling. Discovery is not on the latency
path — it runs once, before a session, driven by a human reading a list.

- **Serialized resolve queue below API 34.** The platform resolver handles one
  request at a time; a second `resolveService` fails `FAILURE_ALREADY_ACTIVE` and
  on several releases wedges the resolver outright. Two hosts, or one host on
  Wi-Fi and Ethernet, is the normal case.
- **API 34+ uses `registerServiceInfoCallback`,** guarded on
  `SDK_INT >= 34` **AND** T-extension 7 — the platform annotates it as needing
  the extension, so an API-level test alone is not the documented guard.
- Callbacks run on a **direct executor**, not `Context.mainExecutor`: that is an
  API-28 call this class does not need, and it is the one arrangement that lets
  publishing a `StateFlow` resume a Compose collector inline while a lock is held.

### Adaptive icon — zero PNGs

`mipmap-anydpi-v26/ic_launcher.xml` + two vector drawables + a `<monochrome>`
layer reusing the foreground. **minSdk is 26, so nothing ever consults density
buckets** — the absence of `mipmap-*dpi` PNGs is correct, and lint's
`ObsoleteSdkInt` warning about the `-v26` qualifier is the same fact stated as a
complaint. Content sits inside a 36-unit radius of centre, so no mask clips it.

### Two client bugs, and the lesson from each

- **"Failed: invalid session handle" on manual disconnect.** `nativeClose` zeroes
  the magic word *before* it finishes tearing down (seconds), and `pollLoop` only
  re-checked the handle on the **timeout** path — leaving the "handled an event,
  looped round" edge unguarded, which is exactly the edge a manual stop lands on.
  Fix: `nativePollEvent` answers `null` for an unrecognised handle, the loop
  checks before every call, and `stop()` posts a clean idle state clearing the
  stale `error`. **A bad handle is a RETURN VALUE on this bridge** —
  `nativeSendInput`→`false`, `nativeFillBuffer`→`FILL_BAD_HANDLE`,
  `nativePollAudio`→`AUDIO_BAD_HANDLE`; `nativePollEvent` was the sole outlier and
  the outlier was the bug. `nativeRelease` was never involved — it takes no handle.
- **"Stuck Searching…"** was a static `Found on this network` header above an
  empty list, read as a result. The header is state now, with an 8 s settle and a
  "Search again" button; the browse keeps running past the settle so a host that
  boots later still appears.

### Still open (deliberately)

- **LAN-direct: the HOST half landed 2026-08-19 (`8837dfa`), the CLIENT selector
  has not.** See the LAN rendezvous section below. `session::open_path` is still
  unconditionally relay-mediated — nothing calls `lan_rendezvous` yet — so the
  observable behaviour is unchanged until the client-side staged selector exists.
- **`network_security_config.xml` lists exact IP literals** (`10.0.0.0`, …), which
  match no real host and do not cover discovered addresses. Currently inert — the
  Rust pairing client is a raw socket that never consults the policy — but the
  declared intent is now misleading.
- The Kotlin handle model is still a raw `Box` pointer + magic word. The poller
  can in principle touch it between the staleness check and the call. Closing that
  for good needs an id-keyed `Arc` registry so an in-flight caller keeps the
  allocation alive.

---

## Teardown QoL (2026-08-17) — physical-mode baseline + End Stream across both client kinds

Two operator-reported teardown bugs, both live-measured and fixed. Read this before
touching `deactivate_after_stream`, the tray, or `ControlMsg::EndSession`.

### Restoring the topology is NOT restoring the mode
**Symptom:** after every stream the physical monitor came back at **1024x768** (a
2560x1440 panel) while `restore_topology` logged success. The service log had the
Worker reporting it on 9 of 11 session boundaries in one day.

**Root cause:** every path that re-lights a physical output hands the mode decision
to Windows — `SDC_TOPOLOGY_EXTEND` derives its own, `SDC_ALLOW_CHANGES` lets
`SetDisplayConfig` re-resolve a supplied mode, and the snapshot `restore_topology`
replays comes from `QDC_DATABASE_CURRENT`, i.e. the CCD *database*, which inherits
whatever the last activation persisted with `SDC_SAVE_TO_DATABASE`. One bad guess
became the thing Nova faithfully restored forever after.

**Fix (`virtual_display.rs`, `PhysicalMode` section):** capture each physical
display's committed mode (`QDC_ONLY_ACTIVE_PATHS`, never the database) before the
stream, persist it to `nova_display_baseline.txt` beside the exe, and push it back
via `force_resolution` + read-back verification at teardown, the boot devnode cycle,
and the orphaned-VDD heal. Deployment note: `nova_display_baseline.txt` is new state
next to `nova.toml`/`nova_paired.json`; deleting it is safe (the next stream
recaptures).

**Two non-obvious rules that are load-bearing:**
1. **The mode change lands AFTER the calls return.** The devnode disable and phantom-
   monitor removal are PnP operations; Windows re-evaluates the display tree
   asynchronously and can re-pick the mode after both return. The first version read
   once, saw the right mode, exited, and the monitor changed seconds later. The
   re-assert now watches for a bounded 2 s and leaves only after **two consecutive**
   clean reads, treating "not in the topology yet" as not-settled rather than
   all-clear.
2. **A Worker start HEALS, it does not learn.** Adopting the observed mode at startup
   turned one lost race into a permanent baseline (1024x768 restored forever). Startup
   re-asserts the persisted baseline; only a machine with no baseline captures there.
   Trade: a hand-changed resolution is adopted at the next stream start, and a Worker
   respawn before that reverts it once.

Live diagnostic: `cargo test -p nova-server --lib physical_mode_restore_live --
--ignored --nocapture` knocks the real display to half size and asserts the restore.

### "End Stream" only knew about Moonlight
`ControlMsg::EndSession` judged "is anything streaming?" from `ClientInfo` alone,
which describes the GameStream session and is empty during an Echo one — so with a
phone mid-stream the tray logged *"no active session — nothing to end"* and the
stream carried on. It now ends both: `SessionManager::force_end(why, EndMode)` for
Echo (returning whether anything was ended) plus the `ClientInfo` path, and clears
`last_configure` explicitly for both so no respawned Worker resurrects an
operator-ended session (Phase 16.1's invariant, no longer riding on `cancelled`).

**One press goes all the way down** — stream stopped AND physical display restored
(`EndMode::TearDown` / `cancelled: true`). A two-stage version was built and rejected
after use: "End Stream" reads as one intention. The tray item still relabels itself to
**"Release Display"** for the state that genuinely produces it — a client that
vanishes without a `/cancel` leaves the display suspended for a fast reconnect — driven
by `stats::teardown_pending`, published from the display itself rather than from intent.

**Echo's `stop_session` is now idempotent:** with no session it used to return
`NotTheOwner` (wrong — no owner exists to not be), which made the app's "End Stream"
button look dead on a second press. It now succeeds and releases the display, while
still refusing when *another* device holds the session or Moonlight is streaming.
**Client-side note:** `EchoController.stop()` zeroes its handle and only calls
`nativeClose` when non-zero, so a second press sends nothing at all — the app's button
is inert when idle by construction. Unnecessary now that press one tears down fully;
making it live again needs a reconnect-and-release path in `echo-android`.

### Tray "Quit Nova" — reported broken, did NOT reproduce
Measured clean twice (1.5 s, both processes gone, full graceful teardown). The Phase 9
threads suspected of hanging exit live in `echo-client`/`echo-android` — on the phone —
and both host entry points end in `process::exit`. What was real: the path was entirely
silent, `request_service_stop()` shelled out to `sc.exe` (whose stdout landed in
nova.log) and discarded the exit code. It now uses native SCM `ControlService`, returns
a `ServiceStopRequest` verdict, logs each step, and **refuses to exit on a refused
stop** — exiting there is a service respawn, not a quit, which is indistinguishable
from "nothing happened".

---

## Session persistence + flow control (2026-08-17) — code complete, **live validation owed**

Detached sessions with hot reconnect, on both client kinds, plus a per-session bitrate
budget. 121 lib tests. Nothing here has been exercised against a real client yet.

### The state model: DETACHED is not ENDED

A client that vanishes without saying goodbye (network drop, backgrounded app, phone in a
pocket) no longer ends its session. **Encoding and transmission stop immediately** — the
GPU and the uplink are not spent on someone who is gone — while the virtual display, the
desktop arrangement and whatever is running on it are **held**, so a reconnect resumes
into them. After `[stream] detach_grace_secs` (default 600) with nobody back, Nova tears
down as if `/cancel` had arrived.

`Deactivate { cancelled: false }` was already exactly this state; what was missing was a
bounded clock, a fast resume, and any equivalent at all on the Echo side.

**Invariants — do not break these:**

1. **The grace clock lives in the MASTER** (`session_watcher`'s `suspended_generation:
   Option<(gen, Instant)>`), never the Worker. The Worker dies on every sign-out, taking
   any Worker-side clock with it, and a sign-out is precisely when a detached session must
   keep counting rather than restart. This also fixed a live bug: `[stream]
   idle_teardown_secs` had been **dead in the deployed split** — `deactivate_worker` calls
   `mark_suspended()`, but only the monolithic `run()` ever polled `suspended_idle_secs()`,
   so a vanished Moonlight client left the virtual display up forever. General lesson,
   third time now (cf. dynamic bitrate): **when a feature moves into the split, check the
   Worker loop has a CONSUMER, not just a producer.**
2. **`grace == 0` means hold indefinitely, NOT expire immediately** — on both paths. A
   configured zero is an operator saying they will end sessions themselves; inverting it
   would make the opt-out the most aggressive setting available.
3. **An explicit end always bypasses the clock.** `EndMode::TearDown` / `cancelled: true`
   tears down at once — that is yesterday's "one press goes all the way down".
4. `detach_grace_secs` supersedes `idle_teardown_secs`, which still works. **Both are
   `Option<u32>`** so "absent" is distinguishable from "explicitly set to the default";
   read only through `StreamConfig::detach_grace()`. An upgraded install that had tuned
   the old name must keep its tuning.

### Display-plane caching + CCD read-back (`VirtualDisplay::resume_suspended`)

`activate_for_stream` rewrites `vdd_settings.xml`, may cycle the devnode, waits for GDI
enumeration, snapshots the CCD database and commits a topology change — seconds of visibly
rearranging desktop. Paying that to arrive at the arrangement already on screen is pure
latency at the exact moment a returning user is watching. `resume_suspended(w,h,fps) ->
Resume::{Reused, Mismatch(why)}` skips it.

- **The committed mode is READ BACK out of CCD (`QDC_ONLY_ACTIVE_PATHS`), never assumed.**
  `active_resolution` is only what this process last *asked* for. Windows re-derives modes
  on its own schedule, `SDC_ALLOW_CHANGES` lets `SetDisplayConfig` substitute one, and PnP
  settles asynchronously after the call returns — the same family of failures that had a
  2560x1440 monitor come back at 1024x768 while the log said success.
- **Anything unknown is a mismatch.** Falling through to full activation is always safe
  (it is what every session did before); guessing wrong streams a display that is not the
  shape the client was promised. Size matches exactly; refresh gets the ±1 Hz tolerance
  `PhysicalMode::matches` uses, because Windows reports 59.951 Hz for a "60 Hz" mode.
- **Never reclaims a display that is not detached** — that would be two sessions sharing
  one display with neither told.
- Only ever succeeds **within one Worker's lifetime**: a respawned Worker's
  `VirtualDisplay` has `active == false`, so a resume across a sign-out correctly takes the
  full path. Wired into both `apply_configure_start` and the monolithic pre-activation.
- The encoder is still rebound and the monitor still renamed on the fast path — only the
  display *construction* is skipped. The returning client may have negotiated a different
  codec/HDR/bitrate, and a detached session can be reclaimed by a **different** device.

### Echo detach + idle reaper (`SessionManager::sweep`)

What Echo had before this: the tunnel sweep in `transport.rs` reclaimed the tunnel *slot*
at `TUNNEL_IDLE_TIMEOUT` (30 s), which dropped the sink, ended the driver, unblocked the
TLS read and returned from `serve_tunnel` — whose cleanup called `release_session_of` →
`stop` → **full teardown**. So a phone that lost signal cost the operator their monitor
arrangement 30 seconds later. That is the behaviour being replaced, and it is *why* both
halves had to change together:

- The sweep now calls `sessions.sweep(media_idle, TUNNEL_IDLE_TIMEOUT)` every 5 s, which
  **detaches** (`KeepDisplay`) and starts the grace clock.
- `release_session_of` now calls `detach_on_disconnect` rather than `stop`. **This is
  load-bearing**: the sweep drops the tunnel in the same tick it detaches, so the
  tunnel-closed path lands microseconds later. Left as a teardown it silently un-did every
  detach the instant it happened — the feature would have been a no-op in production, and
  no unit test saw it because the sweep and the transport were only ever tested apart.
- The distinction on the wire is **"said goodbye" versus "went quiet"**: a client that
  deliberately stops sends `stop_session` over the tunnel BEFORE closing it, and that path
  still tears down in full. Only a silent vanish detaches.

**Invariants — each of these is a real hazard, not a style preference:**

1. **The reap must NOT end the plane if Moonlight has taken the pipeline.** `echo_active`
   goes false at detach precisely so a Moonlight client can claim an idle pipeline — but
   the detached session's grace clock keeps running, and its expiry would send a cancelling
   `Deactivate` that tears down *that* session. It would present as a Moonlight stream
   dying at random, ten minutes after an unrelated phone lost signal. The reap forgets the
   record and touches nothing. Mutation-tested.
2. **Lock order is ALWAYS session → RTP.** Every existing path does this (`start` →
   `plane.begin`, `force_end` → `plane.end`, and `media_supervisor` releases the session
   lock in `seal_video` before taking the RTP lock). The sweep therefore reads
   `rtp.idle_since` FIRST, unlocked, and passes the result in — `live_peer()` exists for
   exactly that. A sweep that queried RTP while holding the session lock would be the sole
   inversion in the system and the sole deadlock opportunity.
3. **`rtp.idle_since` returning `None` means "no news", never "dead".** It tracks only the
   single most recent sender (deliberately — a per-address table on an internet-reachable
   port is a memory footgun), so one stray datagram from a scanner erases the reading.
   Detaching on `None` would let a port scan kill a healthy stream.
4. **Liveness is authenticated or it is a ping, never control traffic alone.** Input and
   mic datagrams that open under the session key are *proof* only the holder sent them; the
   other source is the 500 ms media-socket ping. Judging by control idle alone declared a
   perfectly healthy stream dead 30 s in, live on 2026-08-15.
5. **Detached takeover semantics: another device MAY take over a DETACHED session; a LIVE
   one is still refused** with `HeldByAnotherDevice`. Holding the seat for the whole grace
   period would lock every other paired device out of the host for ten minutes to protect a
   stream nobody is watching. The newcomer inherits the same display; keys are freshly
   minted either way.
6. **Reclaiming calls no `plane.end` at all** — nothing is running, and `end(TearDown)`
   would destroy the very display being reused. **Keys are always minted fresh**, never
   cached across a detach, so a datagram sealed for the old session cannot be replayed into
   the new one.

### Bitrate budget (`src/qos.rs`)

`QosController` moved here from lib.rs unchanged, joined by `video_budget()`. Two layers:
the **budget** is decided once at negotiation from facts that cannot change mid-session;
the **controller** walks up and down underneath it.

- **Cap first, then reserve** — reserving from the raw request would let a client dodge the
  reservation by asking for more.
- `resolution_ceiling()` interpolates a tier table (720p 10 / 1080p 18 / 1440p 30 /
  4K 50 Mbps at 60 fps, ~1x Moonlight's recommendation) on pixel count, scaled by
  `(fps/60)^0.75` — sub-linear because inter-frame prediction improves as cadence rises.
  Tune the table, not the call sites.
- **The tiers were halved on 2026-08-23, and the old 2x doubling is the mistake to
  avoid repeating.** At 1440p120 the old table permitted ~118 Mbps; the client
  negotiated 75, and that flooded the link — sustained loss, ~200 repair requests per
  session, and a rate controller busy reacting to congestion it had been authorised
  to cause. At 50 Mbps the flooding stopped immediately. The ceiling is not a link
  estimator (`QosController` owns the link); it is the point past which more bits buy
  no more picture, and headroom an operator cannot use is a licence to saturate.
- Applied at **both** negotiators (`session_negotiate::negotiate` and
  `SessionRequest::validate`) and computed against the **negotiated** fps, not the
  requested one — an H264 session capped to 24 fps by Level 5.2 must not be budgeted for
  120.
- `[network] audio_reserve_kbps = 512` against a measured ~140 Kbps cost (128 Kbps Opus +
  framing). **Never takes more than ¼ of a session's ceiling**, so raising it for a fat
  link cannot starve a thin one. Echo's mic is upstream and deliberately not counted.
- **The budgeted number IS the QoS ramp ceiling** — `NegotiatedParams::bitrate_kbps`
  becomes both NVENC's CBR target and `QosController`'s `ramp_target`, so recovery
  converges on the cap and never on the raw request. That was free, and it is the reason
  the cap belongs at negotiation rather than in the encoder.
- A **zero** request (no `maximumBitrateKbps` in ANNOUNCE) passes through untouched;
  inventing a bitrate would hide a negotiation failure behind a plausible number.

### "End Stream did nothing — I had to close the app" — the tunnel slot lockout (2026-08-17)

**Symptom:** ending an Echo stream works the first time; a later attempt does nothing, and
only closing and reopening the app makes it register.

**What the log showed:** the session was never ended by an RPC at all — it aged out
(`⌛ tunnel … silent for 30s`) and detached. Just before that:
`🚧 {new port} wants a tunnel but {old port} holds the slot`. The client had moved to a new
source port and was locked out for the remainder of the 30 s timeout, so its
`stop_session` had nowhere to go. Closing the app cannot help — closing it is what starts
the wait.

**Two compounding causes, both fixed:**

1. **`RtpSender::last_rx` remembers exactly ONE sender**, so any other datagram on the media
   port erased the liveness reading for the live tunnel — and in practice that "other"
   address is the client's own re-punch from a new port. The incumbent then looked silent
   on media, `idle_for` fell back to control idle, and a healthy tunnel read as dead.
   Fix: `last_rx_pinned`, one `Instant` for the pinned peer specifically, cleared by
   `reset`/`pin_target`. Not a map — the footgun `last_rx` warns about is a table keyed by
   whatever a stranger sends; this is keyed by the peer Nova itself pinned.
2. **Contention did not shorten the wait.** `TUNNEL_IDLE_TIMEOUT` (30 s) is the right
   patience when nobody is waiting, and the wrong patience when a user is staring at a
   phone that will not connect. New `CONTENDED_IDLE_TIMEOUT` (5 s): when another peer is
   actively asking, an incumbent silent that long hands the slot over.

**Why 5 s is safe only because of fix 1:** a granted session pings every 500 ms, and those
pings are now recorded against the pinned peer no matter who else sends to the port. Before
fix 1, a contender's own packets erased the incumbent's liveness — this shortcut would have
handed away healthy tunnels. **Do not lower `CONTENDED_IDLE_TIMEOUT` further, and do not
reintroduce a control-idle-only test** (that is the 2026-08-15 black-screen-at-30 s bug).

The handover releases the slot but `busy` clears asynchronously, when the served task
unwinds — so the triggering datagram is still dropped and the newcomer arrives on a
retransmit. The win is 30 s → 5 s, not a saved round trip.

### The microphone that "stops working" — VB-CABLE steals the default (2026-08-17)

**Symptom:** the host's microphone registers no sound in any application, with no
error anywhere and no Echo session running.

**Cause, measured:** installing VB-CABLE for microphone passthrough adds a *capture*
endpoint, "CABLE Output", and Windows readily makes a newly arrived capture device the
system default. That endpoint carries **nothing** unless an Echo client is actively
sending microphone audio into the other end of the cable — so every app that uses the
default microphone gets digital silence from a device that is present, healthy and
working exactly as designed. On the dev box: real "Microphone" peaked **0.65**, "CABLE
Output" read **0.0000**.

**Nova does not cause this and cannot restore it.** `SetDefaultAudioDevice` is only ever
called with *render* endpoints (the ghost sink), verified by grep — Nova has never chosen
anyone's microphone. There is nothing for it to put back.

**Diagnose and fix with the shipped tool** (both halves of one question):
```
nova-server.exe --mic-probe listen default 5 <log>   # what does the DEFAULT mic hear?
nova-server.exe --mic-probe listen "Microphone" 5 <log>   # what does a named one hear?
nova-server.exe --mic-probe default "Microphone" 0 <log>  # make that one the default
```
`listen` with the device named `default` (or empty) probes
`GetDefaultAudioEndpoint(eCapture)` — the endpoint applications will actually be handed,
which is the only one whose silence matters. **Shells drop an empty argument**, so the
word `default` exists as the sentinel: PowerShell turns `listen "" 5 log` into
`listen 5 log` and probes an endpoint named "5".

**Note the return convention:** `SetDefaultAudioDevice` returns **0 for success** and a
negative step code for failure — the opposite of the `!= 0` convention the probe entry
points use. `audio.rs::recover_stuck_sink` is the reference caller.

**Deliberately NOT automated.** Nova auto-heals a stuck *output* at startup
(`recover_stuck_sink`) because Nova is what moved it. Doing the same to a *microphone*
Nova never touched would mean silently overriding a device choice the operator may have
made on purpose.

### Echo client: ending a session the app no longer has a handle for

Reported as an RPC failure; it was not. `EchoController.stop()` frees the native handle and
zeroes it, so a second press found `handle == 0`, skipped `nativeClose`, and **sent nothing
at all** — no stale channel to re-latch, the whole native session object was gone.

That matters more now than it did, because a session **outlives the app**: swiped away or
network lost means no `stop_session`, so the host detaches and holds the display for the
grace period with no client left to ask for it back.

**The wrong fix, and what it cost.** First attempt drove a real connection and stopped it
the instant the grant arrived. It landed roughly one press in three, and the log says why:
`⚡ reclaiming its detached session N` → `🎬 session N+1 started` → silence. The teardown
raced the session it had just created, and when it lost, the host learned nothing and the
fresh session detached again — so each press walked the session id up by one. Live
2026-08-17: **four presses for two teardowns.**

**The right one:** `stop_session` is an RPC on the control tunnel. It needs an
authenticated channel and nothing else — no media socket, no keys, no grant. `session::
release` (echo-client) stops after `hello` and asks; `nativeRelease` (echo-android) is the
blocking JNI entry point, the only one here without a handle or a poll loop, because one
request-response has no ongoing state to manage. One press, one round trip, no session
churn, nothing to race.

**Ending a session never needed a session.** If a future change is tempted to reuse the
streaming path for a control-plane action, that is the lesson.

---

## Phase 16 — **ALPHA 2.0** — Session-Survival Architecture: Master/Worker split, lock-screen streaming + remote PIN entry (2026-08-06)

Alpha 2.0's headline: **reboot → connect from Moonlight → see the Windows login screen → type the PIN with the remote mouse/keyboard.** All items below are live-confirmed on the dev box unless marked otherwise.

### 16.1 — Master/Worker split (networking survives sign-out)
Master (SYSTEM service) owns every socket and the client session; Workers come and go beneath it on sign-out, session swap, or crash. `control_supervisor` replays the live session's `ConfigureStart` to each newly-connected Worker, so streaming resumes without the client reconnecting. `session_watcher` (Master) polls `ClientInfo` for the PLAY edge and the active→inactive edge, sending `ConfigureStart`/`Deactivate`. Key invariant: **a non-cancelled `Deactivate` must NOT clear `last_configure`** — a sign-out's suspend would otherwise leave the post-login Worker unconfigured forever ("video never resumes after the session swap").

### 16.2 — Strict frame pacing (static-screen blur) — FIXED
Phase 11's static-frame gate (encode nothing until a 5 s keep-alive) starved the client decoder and let CBR degrade a motionless screen until the mouse moved. Now every missed slot re-submits `capturer.cached_texture()` as a duplicate P-frame ⇒ uninterrupted constant-fps bitstream, idle bitrate spent refining the static image. Gated on `client_connected` so idle-with-no-client keeps NVENC at 0%. `IDR_KEEPALIVE_INTERVAL`/`last_frame_sent` are gone from both loops; the Worker loop also gained the monolithic path's ~1 ms spin-finish dispatch. **Deliberate trade:** Phase 11's "0% encode while streaming a static desktop" signature is intentionally abandoned.

### 16.3 — Login-handoff ghosting (frozen PIN screen after sign-in) — FIXED
`maybe_swap_backend` had no `(Wgc, Default)` arm, so a WGC session bound to the pre-switch desktop survived the Winlogon→Default login and served stale ghost buffers. `DesktopManager` now tracks `wgc_built_generation` (stamped on every path that builds a WGC session); a generation mismatch while back on Default triggers `rebuild_wgc_after_switch()` — drop session+pool, fresh `new_on_device`, 1 s retry cooldown (generation left unstamped so it re-arms). The rebuilt capturer has `has_frame() == false`, so the loop cannot encode a stale surface.

### 16.4 — Universal VDD app routing + Worker-side app launch
`uses_virtual_display`: apps 2/3/4/5 (Steam/Xbox/RetroArch/Virtual Desktop) are always headless; only app 1 (Desktop) mirrors the physical primary. **`/launch` no longer starts apps in the Master** — that spawned them into the service's Session 0, invisible to the stream. Chain: `app_launcher::LAUNCH_VIA_WORKER` (set in `start_master_network`) ⇒ pairing skips its direct launch ⇒ `ClientInfo.pending_app_launch` (set by `/launch`, never `/resume`) ⇒ `NegotiatedParams.launch_app` ⇒ `ConfigureStart.launch_app` ⇒ Worker launches AFTER VDD activation (VDD is primary ⇒ the window lands on it). Master clears the flag post-send so a Worker respawn can't double-launch.

### 16.5 — Fresh-install pairing hang — FIXED
Pairing runs in Master (Session 0, no tray) so `getservercert` blocked forever at "waiting for PIN"; "exit and restart Nova" appeared to fix it only because a manual launch runs the monolithic path. Full relay now: pairing `tray_tx` → Master `nova-pair-dialog-fwd` thread → `ControlMsg::OpenPairDialog` → Worker tray dialog → `ControlMsg::PinRelay` → `control_supervisor` writes pairing's `global_pin`. Manual "Pair Device" from the tray relays the same way. (Pre-pairing `47984 TLS CertificateUnknown` spam is normal client probing — it stops once paired.)

### 16.6 — Lock-screen streaming + remote PIN entry: the **UIPI "silent swallow"** — FIXED
**The lesson worth keeping.** With SYSTEM impersonation + a successful `SetThreadDesktop(Winlogon)`, the Worker's `SendInput` returned SUCCESS and the PIN field stayed empty. Reason: the checks impersonation satisfies (`OpenInputDesktop`, `SetThreadDesktop`, DXGI duplication) are kernel-object ACL checks, which honour a thread's impersonation token — but injected input reaching the credential provider is gated by UIPI/integrity in **win32k, which evaluates the injecting process's PRIMARY token**. The Worker's is the interactive user (High) < Winlogon (System) ⇒ accepted at the API boundary, dropped before the UI, nothing to log. **Signature: capture works, input silently doesn't.**
Fix — `--system-input-helper`: `service::spawn_input_helper()` builds a SYSTEM **primary** token (`create_inheritable_system_token` used AS the process token, like `spawn_host_as_system_fallback`) and `CreateProcessAsUserW`s a minimal helper into the console session with `lpDesktop="WinSta0\Default"` (deliberately NOT Winlogon — that would bind to the secure desktop object live at spawn time). `lib.rs::input_helper_supervisor` owns its pipe/process/`ready` flag; `control_supervisor` detours `InjectInput` there while `secure_desktop && ready`, else falls through to the Worker (spawn/connect failure ⇒ never worse than before). `ControlMsg::SecureDesktopChanged` (Worker→Master, 250 ms poll task) drives the lifecycle — only the Worker can observe the boundary. **Gamepad packets stay on the Worker** (`input::is_gamepad_packet`): ViGEmBus is a kernel bus device, never UIPI-blocked, and routing it would materialise a second virtual pad on every lock. Helper runs on a **current-thread** runtime — desktop attachment is thread-affine thread-local state, so the recv→inject loop must never migrate threads.
Injection hardening in `input.rs`: `send_input_synced` funnels all mouse/keyboard injection and, if `SendInput` inserts 0 events, force-resyncs the desktop and retries once (Sunshine's `send_input` + `syncThreadDesktop` model); `sync_desktop_for_input(force)` now records the desktop generation only once the desired state is REACHED (stamping it before a failed attach meant input stayed dead for the whole interlude); `OpenInputDesktop` uses `DF_ALLOWOTHERACCOUNTHOOK` (Sunshine parity); `ALWAYS_FOLLOW_INPUT_DESKTOP` mode for the helper (no desktop-switch monitor in that process).

### 16.7 — Pre-login Worker crash-loop — FIXED
WGC `0x80070424` pre-login with no usable backend made `run_worker` exit via `?`; the service's 4→60 s respawn backoff then also delayed post-login recovery. The Worker now retries `DesktopManager::new_wgc` in place every 3 s, staying alive with pipes and tray retry intact. Also: any `AcquireNextFrame` error (live: `0x887A0001` at dismissal) now sets `access_lost` so the manager rebuilds/swaps instead of the capture thread dying silently.

### ✅ [RESOLVED & LIVE-VALIDATED - 2026-08-11] sign-out stream recovery (was "🐛 Open bug for the next polish pass")
**NOT AN ACTIVE ITEM — do not re-propose.** Fixed and live-confirmed on 2026-08-11: signing out
mid-stream now recovers to the logon/PIN screen without a client reconnect. Everything below is
preserved as the diagnosis record only. The rules that came out of it are the load-bearing part —
ARSO locked-session tokens are not "signed in", wire-index continuity must survive a Worker
respawn, WGC never works under SYSTEM on any desktop, and the client-connected event is dead in
the split. Read those before touching `service.rs`'s upgrade path or capture-backend routing.

**Symptom:** signing out mid-stream drops the client to a permanent black screen; it never falls back to showing the logon/PIN screen. Manual disconnect + reconnect in Moonlight recovers it. Reboot → lock screen → remote PIN works fine, so this is specific to the *interactive → sign-out* transition. Deliberately deferred (user's call, "Alpha 2.0" ships with it).
**Plan of attack (start here, in order):**
1. **Read `nova-service.log` + `nova.log` across the sign-out boundary first.** Establish whether (a) the replacement SYSTEM-fallback Worker ever spawned, (b) it reported `WorkerReady`, (c) `🔁 Master: replaying ConfigureStart to newly-connected worker` fired, and (d) frames resumed (`📊 RTP/s`). That single question splits the whole search space.
2. **Prime suspect — `last_configure` cleared or never replayed.** `stop_host` on session change sends a graceful stop; verify the sign-out path's `Deactivate` is `cancelled: false` (suspend) and that nothing clears `last_configure` (16.1's invariant). If the replay fires but no frames flow, suspect the Worker applying `ConfigureStart` while the VDD/CCD calls fail under the SYSTEM-fallback token (`is_system_fallback` skips VDD activation by design — confirm capture still binds *something*).
3. **Second suspect — RTP/session continuity.** `session_watcher` only sends `ConfigureStart` once per `session_generation`; if the sign-out produced a `Deactivate` that reset `active_generation` without a new PLAY, the new Worker gets configured but `rtp_sender` may be reset/unlearned (`frame_index`, learned client target). Check whether `📦 frame 1` / `🎯 learned client video target` reappear.
4. **Third — the media pipe.** Confirm `🔗 Master: worker media pipe connected` for the new Worker; a Worker that connects control-only would encode into a dead pipe (silent black).
5. Only then consider forcing an IDR + `rtp_sender.reset()` on Worker adoption, which is the likely one-line fix if the client is simply waiting on a keyframe whose reference chain died with the old Worker.

---

## Phase 15 — Secure-desktop capture (WGC+DDA dual backend), two-process privilege model, audio single-owner (2026-07-09)

Phase 15 is the "shippable, no-obvious-gaps-vs-Sunshine/Moonlight" push. The confirmed decision (do the full architecture, no half-measures): dual-backend capture (WGC primary + DDA secure-desktop fallback), a thin SYSTEM launcher service that spawns the interactive host, desktop-switch detection with seamless backend swap, and a single-owner audio lifecycle. Reference sources (patterns only, do not copy): Sunshine `C:\Sunshine-2026.516.143833` (`display_base.cpp` `syncThreadDesktop`, `display_ddup.cpp`, service arch in `misc.cpp`), Apollo `C:\Apollo-0.4.6`.

### Root causes driving Phase 15
- **Secure desktop is uncapturable today.** Nova runs as ONE interactive elevated process (`NovaServerBoot` task, `InteractiveToken`+`HighestAvailable`). WGC is bound to the interactive desktop and delivers black frames while the UAC/Winlogon secure desktop (`WinSta0\Winlogon`) is up. DDA (`IDXGIOutputDuplication`) keeps producing frames across the switch, but only from a thread that has `SetThreadDesktop(Winlogon)`, which needs the elevated/SYSTEM-derived token the launcher service provides. Hence WGC-primary + DDA-fallback, swapped on desktop-switch detection.
- **Audio lifecycle bug — dual ownership of the default render device (CONFIRMED via code audit).** TWO subsystems independently cache-and-restore the default endpoint: `audio::SinkGuard` (`audio.rs` — caches current default, swaps to virtual sink, restores on Drop) AND `virtual_display::VirtualDisplay` (`saved_audio_endpoint`, cached in `activate_for_stream`, restored in `deactivate_after_stream`, mirrored into `EMERGENCY_SNAPSHOT`). If the VDD cache runs while the sink swap is already engaged (the "already active" `/resume` re-activation at `lib.rs` ~830, or overlapping zombie sessions), VDD caches the *virtual sink* as the "real" endpoint and later restores the system TO the sink → host stuck silent. Separately the shim's `InitAudioCapture`/`CleanupAudio` are process-GLOBAL with no per-session guard, so an overlapping `/resume` can null the new session's capture client mid-start ("doesn't reliably start"). Fix = single ownership + a global init/cleanup mutex.

### 15.0 — Phase 0 (non-breaking scaffolding) — DONE (2026-07-09)
- **Capture abstraction layer.** `src/capture.rs` → `src/capture/` module: `mod.rs` (`trait DesktopCapture`, `enum BackendKind`, `enum CaptureBackend { Wgc, Dda }`, `struct DesktopManager`), `wgc.rs` (the existing `WgcCapturer`, moved verbatim — zero logic change), `dda.rs` (`DdaCapturer` — inert Phase-0 stub built from the shared `ID3D11Device`, real `IDXGIOutputDuplication` lands in Phase 2). `capture::WgcCapturer` is re-exported so `lib.rs` call sites are byte-for-byte unchanged; `DesktopManager` is defined and compiles but is NOT yet wired into `lib.rs` (Phase-0-inert items carry `#[allow(dead_code)]` with a Phase-2 removal note). Static-dispatch enum, not `dyn`, to keep the frame hot path zero-cost. `cargo check --lib` clean.
- **Secure-desktop UAC option (clean, reversible).** Installer choice: `nova.iss` `[Tasks]` `disablesecuredesktop` (UNCHECKED by default — explicit opt-in) + `[Registry]` write of `HKLM\...\Policies\System\PromptOnSecureDesktop = 0` with `Flags: uninsdeletevalue` (uninstall removes it → Windows default = secure desktop ON restored). Runtime counterpart `src/secure_desktop.rs` (`pub mod`): `is_prompt_on_secure_desktop()` / `set_prompt_on_secure_desktop(bool)` with native `RegSetValueExW` + elevated `reg.exe` fallback (same dual-layer idiom as the VDD `VDDPATH` writes), for a future tray toggle / diagnostics. Honest security framing in the module docs: the secure desktop defeats UAC-spoofing malware; disabling it is the documented trade-off RDP/AnyDesk/TeamViewer users routinely accept.

### 15.1 — Phase 1a: audio single-owner lifecycle — DONE (2026-07-09), not yet live-validated
- **`src/audio.rs` is now the SOLE owner of default-render-endpoint state.** New pieces:
  - `ORIGINAL_ENDPOINT` static (claim-once via `Mutex<Option<Vec<u16>>>::take`, poison-proof lock) — the ONLY place in the process that remembers the pre-stream endpoint. `pub fn arm_endpoint_restore()` (idempotent, earliest caller wins; refuses to arm the virtual sink itself) captures it; `restore_original_endpoint()` claims it, falling back to `recover_stuck_sink()`'s live-query recovery when nothing is armed — which also HEALS the old SinkGuard gap where "sink was already default at engage" left the host silent on stop. `pub fn emergency_restore_default_endpoint()` is the same claim for process-death paths.
  - **Arm-before-VDD-flip is load-bearing:** when the VDD becomes primary, Windows can auto-flip the default endpoint to the VDD's HDMI audio device (this was the real reason `VirtualDisplay` had its own cache). lib.rs calls `audio::arm_endpoint_restore()` immediately BEFORE both `vd.activate_for_stream` sites (pre-activation + PLAY-time fallback); `start_for_stream` arms again as fallback for non-VDD sessions.
  - `AudioCaptureManager` (replaces `AudioStreamer`; one instance in `run()`): `start_for_stream()` FIRST does a blocking `stop_and_release()` of any previous session — killing the `/resume`-over-zombie race where the old `audio_streamer = Some(AudioStreamer::start(..))` pattern evaluated the new start BEFORE dropping (and thus before joining) the zombie, letting the zombie's `CleanupAudio` null the new session's WASAPI state. `stop_and_release()` joins everything AND runs the endpoint restore even when no audio thread ever started (covers `/cancel` before PLAY after the VDD flip already happened); Drop = stop_and_release. In lib.rs the stop runs BEFORE `deactivate_after_stream`.
  - `SHIM_CAPTURE_ACTIVE` AtomicBool gate around the shim's process-global `InitAudioCapture`/`CleanupAudio` (compare_exchange with 2 s retry; released after `CleanupAudio` completes) — enforcement of the no-overlap invariant, loud error instead of silent corruption.
- **`VirtualDisplay` no longer touches audio:** removed `saved_audio_endpoint` field + `cache_default_audio_endpoint()` (and the `Win32_Media_Audio`/`Win32_System_Com` imports + local `SetDefaultAudioDevice` extern), removed `audio_endpoint` from `EmergencySnapshot`. `emergency_restore_for_shutdown` now calls `crate::audio::emergency_restore_default_endpoint()` — including on the no-snapshot early-return path (a non-VDD stream can have the sink swap engaged with no display snapshot armed).
- `cargo check` clean; all 8 runnable `cargo test --lib` tests pass (the 2 "unused BOOL" test-build warnings at virtual_display.rs:3231/3272 are pre-existing, in `#[ignore]`d GDI diagnostics).
- **Live validation needed:** stream start/stop audio on Xbox + Android, `/resume` after quitting Moonlight without disconnect (zombie path), `/cancel` before PLAY, and host-audio-restore after each.

### 15.1b — Phase 1b: desktop-switch detection — DONE (2026-07-09), detection only
- **`src/capture/desktop_switch.rs`** — `DesktopSwitchMonitor` (lifecycle handle) + process-global state (one input desktop per session; `WINEVENTPROC` has no user-data pointer, so state is atomics: `CURRENT` kind + `GENERATION` transition counter). Two detection layers on one background thread (`nova-desktop-switch`): `SetWinEventHook(EVENT_SYSTEM_DESKTOPSWITCH, WINEVENT_OUTOFCONTEXT)` (event callbacks delivered via the thread's message pump) + a 250 ms `MsgWaitForMultipleObjects`-timeout poll fallback that also covers hook-install failure. Every trigger re-queries `OpenInputDesktop`+`GetUserObjectInformationW(UOI_NAME)` — the DESKTOPSWITCH event doesn't say which desktop is active.
- **Load-bearing classification rule:** `OpenInputDesktop` failing (commonly `E_ACCESSDENIED`) is treated as `InputDesktop::Secure`, not an error — the Winlogon desktop's ACL only admits SYSTEM/winlogon, so "can't open the input desktop" usually MEANS the secure desktop is up. Phase 2's SYSTEM-derived token will open it for real.
- **Read API for Phase 2 (lock-free, hot-loop safe):** `current_input_desktop()` (`Default`/`Secure`/`ScreenSaver`/`Other`/`Unknown`) + `switch_generation()` (monotonic; swap logic compares generations so a fast Default→Secure→Default flip between reads is still visible). Transitions log once with source tag (`event`/`poll`/`startup`); steady state is silent. `Unknown` query results (mid-switch teardown) keep the last state — no flapping.
- **NO swap behavior:** nothing consumes the API yet (`#[allow(dead_code)]` with Phase-2 removal notes). lib.rs spawns the monitor at startup (named handle — kept alive for the whole `run()`), so live sessions log real UAC/logon transitions to validate detection ahead of Phase 2.
- New `windows` crate features (bindings only, zero new compiled/linked code — per rule #1): `Win32_UI_Accessibility`, `Win32_System_StationsAndDesktops`.
- Tests (`capture::desktop_switch::tests`): live query classifies the interactive desktop as `Default`; generation bumps exactly once per transition, never on repeat observation. Full suite: 10 passed / 0 failed / 7 ignored.
- **Live validation for Phase 2 readiness:** trigger a UAC prompt during a stream and confirm the log shows `Default → Secure` (likely via the poll path with an access-denied classification) and `Secure → Default` on dismissal.

### 15.3 — Pre-login "device connect/disconnect" boot loop — FIXED (2026-07-11), pending live boot validation
**Symptom:** from power-on until login, the Windows device connect/disconnect chime looped forever; stopped at login. **Diagnosis (from `nova-service.log` + `nova.log` of the 2026-07-11 14:40 UTC boot):** the service spawned the host pre-login and the host CRASHED within ~1 s every time; the service respawned it every 2 s reconcile tick, and each host start cycles the VDD devnode in `ensure_enabled_at_boot` (enable → ding, disable → dong) = the audible loop. Two independent pre-login crash modes, both fixed:
1. **`Instant` underflow panic (lib.rs:488/1044):** `Instant::now() - Duration::from_secs(30)` — `Instant` is QPC-since-boot on Windows, so a service-launched host starting <30 s after power-on panics ("overflow when subtracting duration from instant"). Only the service path ever runs that early (the old logon task couldn't), which is why it never hit before 15.2c. Fix: `checked_sub(...).unwrap_or_else(Instant::now)` at both sites.
2. **WGC init failure was fatal:** pre-login the input desktop is Winlogon and WGC's broker needs a real user session (`0x80070424`), so `DesktopManager::new_wgc` erred and `run()` exited → respawn loop. Fix: **DDA-first startup fallback** — `new_wgc` now falls back to `DdaCapturer` (built on a fresh `WgcCapturer::create_d3d11_device()`, now `pub(crate)`), which via the service's `--system-token` SYSTEM impersonation is exactly the backend that CAN capture the logon/lock screen. This is what makes the actual design goal work: Moonlight can connect at the lock screen and the user types their Windows PIN remotely. After login, the existing swap machinery returns to WGC; a new **idle heal** arm in the lib.rs frame loop (`else if backend_kind()==Dda { maybe_swap_backend() }`) hands the desktop back to WGC even when no client is connected (an idle DDA backend would otherwise hold the SYSTEM-impersonation thread + the output's single duplication slot forever). WGC→DDA swaps remain gated on `client_connected` so unwatched UAC prompts don't churn backends.
3. **Tray panic (tray.rs:80):** `Shell_NotifyIconW` needs the Explorer taskbar; pre-login the `.expect()` panicked the tray thread every spawn. Now retries every 10 s until the shell exists (menu/icon rebuilt per attempt since the builder consumes them), so the icon appears after login instead of never.
4. **Service crash-loop damper (service.rs worker):** any host exiting <30 s after spawn now triggers exponential respawn backoff (4→8→…→60 s, reset by a healthy run or session change; dead handle dropped before the backoff wait). Defense-in-depth: no future startup crash can ever be an audible 2 s loop again.
**Live validation:** reboot, do NOT log in — expect ONE devnode cycle, no chime loop, host alive on DDA showing the logon screen; pair/connect from Moonlight at the lock screen, type PIN, confirm WGC swap-back after login (`🔀 DDA → WGC`) and tray icon appearing post-login.

### 15.4 — HEVC/HDR10 pan micro-stutter batch (2026-07-13) — code complete, live pan-test pending
Symptom: H264/SDR buttery smooth, subtle rhythmic micro-stutter on heavy camera pans at 10-bit HEVC HDR10. Audit found FOUR compounding hot-path costs, all of which scale with exactly the HDR/pan workload (bigger frames ⇒ more packets ⇒ more send time; FP16 ⇒ 2× copy bytes):
1. **RTP send ran ON the capture/encode thread (the big one).** `send_frame` built shards, computed RS-FEC parity, and spin-paced 10-packet batches synchronously — a 60+-packet HEVC pan frame cost 1.5–3 ms of the 8.33 ms 120 fps budget, every frame, rhythmically. Fix (`rtp.rs` restructured): dedicated `nova-rtp-send` worker thread (THREAD_PRIORITY_HIGHEST — one notch under the capture thread) owns a `TxEngine` with ALL per-frame state; the capture-thread `RtpSender` handle queues frames over an ordered command channel with **recycled payload buffers** (≤3 in flight, zero steady-state alloc) and NEVER blocks: if the worker is ≥3 frames behind, `send_frame` returns false and lib.rs drops the frame + `request_idr()` (a silent drop would break the P-reference chain; log rate-limited). Ping-learning (`try_learn_target`) stays on the capture thread via a cloned socket handle (recv side only); learned targets/`configure`/`reset`/codec flags travel through the same channel as frames so ordering vs. session boundaries is exact. Frame-type classification is now passed INTO `send_frame` (lib.rs already computes it for the first-IDR gate) — the old code full-scanned every payload twice.
2. **Pacing gap now bounds burst rate independently of frame size.** Old: fixed fps-scaled gap (150 µs at 120 fps) between 10-packet batches ⇒ a big pan frame still blasted ~750 Mbps micro-bursts at the AP. New (`TxEngine::send_frame`): the frame's batches spread across ≤40% of the frame interval — `gap = clamp(0.4·interval/batches, 40–300 µs)` — capping peak transmit rate at ~2.5× the nominal stream bitrate for ANY frame size; small frames keep a gentle 300 µs ceiling. Off-thread, so the spread costs the capture loop nothing.
3. **shim.cpp EncodeFrame: per-frame GPU event-query busy-spin + double full-frame copy removed.** The `g_cleanBgTex` intermediate + `g_copyFence` `GetData` spin existed to stop `IDXGIOutputDuplication::ReleaseFrame` letting DWM overwrite the source mid-copy — obsolete since WGC/DDA: `dxgiFrame` is Nova's OWN stable cache texture (wgc.rs `cache_frame` / DDA staging upload), written only by the capture thread on the same immediate context, so same-context ordering + NVENC's driver-side mapped-resource sync make the fence and the extra copy pure overhead (at 4K FP16 the removed copy alone was ~66 MB/frame of GPU traffic; the spin stalled the CPU for a full GPU-queue drain each frame). Single `CopyResource(g_compositeTex, dxgiFrame)` remains — refreshed from source every call, so static-desktop replays still can't stamp cursor trails, and the (DDA-only, currently dormant) cursor overlay keeps its render-targetable surface.
4. **Timer/dispatch jitter:** `timeBeginPeriod(1)` at startup (Windows default ~15.6 ms tick is COARSER than the 8.33 ms 120 fps budget — every tokio pacing sleep rounded into multi-ms jitter; Sunshine/Apollo do the same; `Win32_Media` feature was already implied by `Win32_Media_Audio`, bindings-only). While `client_connected`, the frame loop sleeps to ~1 ms before the slot and spin-finishes the remainder for exact dispatch; idle keeps the plain sleep (no CPU burn with nobody watching). Also gated the previously-unconditional per-frame `[ENC]` println (a blocking WriteFile to nova.log at 120 Hz on the hot path) to first-10-frames + IDRs.
- Thread-contention audit result (no further change needed): capture→convert→encode stays single-owner on the TIME_CRITICAL main thread (the D3D11 immediate context is not thread-safe — do NOT move conversion off it); audio has its own MMCSS threads; control/RTSP/pairing are separate; the only cross-thread hot-path state is now the ordered command channel.
- Verified: `cargo check` clean, 11/11 runnable `cargo test --lib` pass (RTP wire-format tests exercise the threaded sender over loopback: frame_index=1 first frame, reset semantics, stale-ping relearn), release build clean.
- **Live validation needed:** 4K@120 HEVC Main10/HDR10 heavy-pan session — expect flat frame cadence (no rhythmic stutter), `📊 RTP/s` unchanged, no "RTP send queue full" lines on a healthy LAN; regression-check H264/SDR smoothness and static-desktop 0% Video Encode idle. **15.4 CONFIRMED WORKING live (2026-07-13)** — user reports the micro-stutter is gone.

### 15.5 — Batch-2 close-out: graceful service→host stop + single-instance guard (2026-07-13) — code complete
Closes the two refinements left open in 15.2c (its live-validation items 3 and 4). The service architecture itself (SYSTEM launcher, Winlogon DDA capture, WGC↔DDA handoff) was already built and live-confirmed — do NOT rebuild it.
- **Cross-process graceful stop (`Global\NovaHostShutdown`, manual-reset event).** TerminateProcess skips every destructor/console handler, so a service-initiated stop (installer upgrade `sc stop`, manual stop, fast-user-switch respawn) used to strand the VDD headless topology + virtual audio sink until the next boot's healing pass. Now: the HOST creates the named event at startup (`service::spawn_host_shutdown_watcher`, thread `nova-host-shutdown`) and funnels a signal into the same `shutdown_tx` watch channel as the tray "Quit" → full graceful teardown. The SERVICE's `stop_host()` signals the event, grace-waits `HOST_GRACEFUL_EXIT_MS` (6 s), then TerminateProcess as backstop — used on BOTH the final-stop path and the session-change respawn (old session's host now restores topology before the new session's host spawns). Design notes: manual-reset + `ResetEvent` on create so a stale signal (host crashed before consuming) can't instantly kill the next host; `Global\` namespace crosses Session 0↔1 (elevated host has SeCreateGlobalPrivilege; SYSTEM opens anything with default SD). Host-initiated tray-Quit is unchanged (`request_service_stop` → the service's extra event-signal lands on an already-exiting host, harmless; the reverse extra `sc stop` on a service-initiated shutdown errors on STOP_PENDING and is ignored).
- **Machine-wide single-instance mutex (`Global\NovaServerHostSingleton`).** Claimed at the very top of `run()` (right after logger init, BEFORE any VDD/port/audio state is touched): a second host (task+service overlap, double manual launch) now logs `🚫` and exits 0 cleanly instead of cycling the VDD devnode and crash-fighting over ports. Creation failure (unelevated ⇒ no SeCreateGlobalPrivilege) proceeds unguarded with a warning — port-bind conflicts remain the backstop. Guard held in a named local for all of `run()`; kernel releases it at process exit, so the service's respawn after a Quit acquires it cleanly.
- `cargo check` clean; 11/11 tests; release build clean.
- **Live validation (Batch 2 test pass):** (a) reboot without login — one devnode cycle, no chime loop, Moonlight connects at the lock screen (DDA), PIN login → `🔀 DDA → WGC` + tray icon appears; (b) `sc stop NovaService` mid-stream — nova.log shows `🛑 Service requested shutdown` + graceful teardown (display/audio restored) instead of a hard kill; (c) start a second host manually while the service host runs — expect `🚫` clean exit; (d) tray Quit still stops service without relaunch. — **(b) and (c) already verified live on the dev box during deployment (2026-07-13): singleton 🚫 exit 0 confirmed; sc stop produced the full graceful teardown log.**

### 15.6 — "Ghost" audio orchestration close-out: sink override + mid-session routing watchdog (2026-07-13) — code complete
User's "Batch 3" ask (IPolicyConfig endpoint swapping + state preservation + teardown) was ALREADY BUILT in Phase 15.1 (audit confirmed: `arm_endpoint_restore`/`ORIGINAL_ENDPOINT` state preservation armed pre-VDD-flip; `IPolicyConfig::SetDefaultEndpoint` with manual vtable/GUIDs in audio_shim.cpp across all 3 ERoles; claim-once restore on every teardown path incl. crash recovery + 15.5 service stops). Do NOT re-implement. The user-reported symptom ("audio plays out loud on host / sometimes missed by capture") mapped to two REAL gaps, both fixed:
1. **`[audio] endpoint_override` (nova.toml) finally wired** — was parsed + printed since Phase 9 but never consumed. New shim export `FindAudioDeviceByName` (case-insensitive friendly-name substring OR exact endpoint-id match over ACTIVE render endpoints); `audio::set_sink_override()` stores it at startup (lib.rs calls it right after config load, then re-runs `recover_stuck_sink` since a stuck custom sink is only now recognisable); new resolver `find_virtual_sink_id()` = override-first → built-in list (Steam Streaming Speakers / VB-CABLE) — used by ALL sink-identity consumers (`recover_stuck_sink`, `arm_endpoint_restore`'s refuse-to-arm check, `SinkGuard::engage`). Lets the VDD's own HDMI audio endpoint (or VoiceMeeter etc.) serve as the ghost sink with zero extra drivers. recover_stuck_sink also now refuses the degenerate "restore target == the sink itself" case possible with an override.
2. **1 Hz mid-session routing watchdog** (in `send_pcm_loop`; `CaptureRoute` enum): WASAPI loopback binds ONE device at init and never follows default changes. (a) `PinnedSink` (client-only): if the default drifts off the sink (late device arrival — e.g. the VDD's HDMI audio endpoint enumerating seconds AFTER activation — or user fiddling), RE-ASSERT the sink via SetDefaultAudioDevice (throttled log; armed pre-stream endpoint still restores at session end). (b) `FollowDefault` (host_audio, or no sink): a default change returns `SendExit::DeviceChanged` → `audio_send_loop` tears down capture (own per-capture stop flag — new `CaptureSession` struct, SHIM_CAPTURE_ACTIVE released) and REBINDS onto the new default, 300 ms settle, same session. `AudioTxState` (target/seq/timestamp) lives OUTSIDE the rebind loop — seq/timestamp continuity across rebinds (a reset to 0 would look like a stream restart to moonlight-common-c). SinkGuard engages once per session (restore semantics unchanged).
- `cargo check` clean; 11/11 tests; release build clean (new shim export links).
- **Deployment notes (2026-07-13, dev box):** Nova was UNINSTALLED on the box mid-session (service deleted, `C:\Program Files\Nova Server` wiped — pairings/certs LOST, all devices must RE-PAIR against the regenerated cert). Redeployed manually: fresh exe+dll+`VirtualDisplayDriver\` payload, `--install-service`, both drivers reinstalled via bundled devcon (`devcon install MttVDD.inf 'Root\MttVDD'` from the INF's own dir — NOTE the HWID backslash needs shell-quoting or devcon gets `RootMttVDD` and fails exit 2). VDD preflight healthy after reinstall.
- **VAD (Virtual Audio Driver by MTT) — bundled but CANNOT LOAD (problem code 52):** the payload ships `SignedDrivers\x86\VAD\VirtualAudioDriver.{inf,sys,cat}`, HWID `ROOT\VirtualAudioDriver`, endpoint name "Virtual Audio Driver by MTT". Its .sys/.cat are validly CODE-signed (SignPath Foundation/GlobalSign) but NOT Microsoft-attestation-signed — kernel-mode audio drivers under Secure Boot require attestation, so Windows blocks it (CM_PROB 52). (MttVDD loads fine because IddCx = user-mode.) Do NOT enable test-signing/disable Secure Boot to work around it; get an attestation-signed VAD build upstream. Until then: **Steam Streaming Speakers is present on the dev box and serves as the ghost sink via the built-in list**; live nova.toml has `endpoint_override = "Virtual Audio Driver by MTT"` armed for the future — the resolver warns "matched no active render endpoint" and falls through to Steam's sink by design (clear the override to silence the warning).
- **Live validation:** (a) client-only stream → host speakers silent (Steam Streaming Speakers sink), audio on client; (b) change the default output in Windows sound settings mid-stream → client-only: log shows re-assert + audio keeps flowing; host_audio: log shows rebind + audio follows; (c) confirm the pre-stream endpoint still restores on disconnect//cancel/tray-quit/sc-stop; (d) RE-PAIR Pixel + Xbox first (fresh cert).

### Backlog
- **WGC capture border removal** — DONE (2026-07-10). `session.SetIsBorderRequired(false)` in `wgc.rs::open_session` (best-effort `let _ =` — needs Win10 20348+/Win11; older builds keep the border rather than failing capture). No explicit `RequestAccessAsync(Borderless)` consent call was needed for the unpackaged elevated host.
- **DDA cursor missing with HDR10** — DONE (2026-07-10). `blend_cursor` only handled BGRA8; HDR sessions duplicate the secure desktop as FP16 scRGB, so the blend no-op'd. Added `blend_cursor_fp16` (sRGB→linear via `srgb8_to_linear`, half-float read-modify-write via hand-rolled `f16_to_f32`/`f32_to_f16`) — all three shape types. SDR cursor white (sRGB 255) → scRGB 1.0 to match DWM's SDR composite.
- **[RESOLVED & LIVE-VALIDATED - 2026-08-11] AV1 (Main8/SDR) — ROOT CAUSE FOUND & FIXED (2026-07-11), CONFIRMED WORKING live on Pixel 9 Pro same day. NOT AN ACTIVE ITEM — do not re-propose. The only AV1 work still genuinely open is Main10/HDR (`0x2000`), which needs an RTX 40-series GPU plus a P010 AV1 shim config.** The failure that survived all 2026-07-10 fixes below (client never renders, endlessly re-requests IDRs, times out — while Apollo AV1 works on the same phone/GPU) was **the NVIDIA SDK sample class wrapping AV1 output in an IVF container**: `NvEncoder` defaults `bUseIVFContainer=true` and, for `NV_ENC_CODEC_AV1_GUID` ONLY, prepends a 32-byte "DKIF" IVF *file* header to the first packet and a 12-byte size+PTS IVF *frame* header to EVERY frame (`NvEncoder.cpp:657`). Moonlight passes the payload straight to the AV1 decoder — those non-OBU bytes make every frame undecodable (H264/HEVC never affected; the wrapper is AV1-only, which is why only AV1 broke). Proven with a local shim harness (dumps + OBU walker): pre-fix frame 1 began `44 4b 49 46` "DKIF"; post-fix the stream is clean `TD → SEQ_HDR → FRAME [→ PADDING]` on keyframes, `TD → FRAME` on P-frames, sizes exactly 44/12 bytes smaller. **Fix:** `NvEncoderD3D11` ctor takes/forwards `bUseIVFContainer`; shim.cpp passes `false`. Also (Apollo-parity audit vs `C:\Apollo-0.4.6\src\nvenc\nvenc_base.cpp`): removed the speculative forced `av1.level`/`tier` block (Apollo ships level AUTOSELECT and works — the "autoselect emits level 31" theory was wrong) and added `av1.chromaSamplePosition=1`. Verified-correct while diagnosing (do not re-suspect): `lastPayloadLen` = header-inclusive stream-tail length exactly as moonlight-common-c's non-NAL truncation path expects (no Sunshine gate), and `rtp.rs::av1_is_keyframe`'s OBU/LEB128 walk is sound.
- **[RESOLVED & LIVE-VALIDATED - 2026-08-11] AV1 — earlier layers (2026-07-10), all real but not the final blocker. Historical record only.** Prior symptom: stream starts, desktop never shows, disconnect on the bitrate watchdog. Root cause was NOT packetization (GameStream's NV_VIDEO_PACKET shard/FEC format is codec-agnostic) — it was **frame-type detection**: `detect_frame_type` did HEVC NAL parsing on AV1's OBU bytes, never matched an IDR, so every frame was marked P (1) and the client never got a keyframe. Fix:
  1. `codec_mode_support` `0x301` → `0x1301` (adds AV1 Main8 `0x1000`); `from_video_format` already maps `0x1000`→Av1 and rtsp.rs already offers `a=rtpmap:98 AV1/90000` + `bitStreamFormat=2`.
  2. `rtp.rs`: new `is_av1` flag (`set_codec(is_hevc, is_av1)`, no longer folds AV1 into is_hevc). `detect_frame_type` gains an AV1 path: `av1_is_keyframe()` walks the OBU stream (LEB128 `obu_size`) and returns IDR when an `OBU_SEQUENCE_HEADER` (type 1) is present — NVENC emits the seq header only with key frames, and Nova's IDRs are all on-demand with `NV_ENC_PIC_FLAG_OUTPUT_SPSPPS` (shim.cpp:1472) which inlines it for AV1 too. Unit test `av1_sequence_header_is_detected_as_idr`.
  3. **`shim.cpp` had NO AV1 config block** (only H264/HEVC) — AV1 ran on raw NVENC defaults, so frames encoded + IDRs were detected (`frame_type=2` confirmed live) but the client showed a **black screen** (undecodable stream). Added an `NV_ENC_CODEC_AV1_GUID` block mirroring H264/HEVC + Sunshine's AV1 config: `NV_ENC_AV1_PROFILE_MAIN_GUID`, `repeatSeqHdr=1`, `idrPeriod=NVENC_INFINITE_GOPLENGTH`, `outputAnnexBFormat=0` (low-overhead OBU — what Moonlight expects, NOT Annex-B), `chromaFormatIDC=1`, `enableBitstreamPadding=1`, 8-bit, `maxNumRefFramesInDPB=5`, `numFwdRefs=1`, BT709 color.
  - **Live validation needed:** stream AV1, confirm the desktop now DECODES (frame_type=2 was already confirmed; the black screen was the missing shim config). AV1 Main10/HDR (`0x2000`) is NOT enabled — the shim's AV1 path is 8-bit; that's a follow-up (needs the P010/Main10 AV1 config + `from_video_format` mapping 0x2000). **NVENC AV1 encode requires RTX 40-series/Ada** — on older GPUs the AV1 session fails to init.

### [RESOLVED & LIVE-VALIDATED - 2026-08-11] 15.2a/b — DDA backend + live WGC↔DDA swap
**NOT AN ACTIVE ITEM — do not re-propose.** Code DONE 2026-07-09; the backend and the live swap are
live-confirmed (secure desktop visible on the client, clean `🔀 WGC → DDA` / `🔀 DDA → WGC`
transitions), and the path has been exercised continuously since. The "live validation" bullet
below is historical. Later DDA truths that supersede parts of it: a `LastPresentTime==0` acquire is
a pointer-only update and must NOT be encoded (that was the UAC-screen hover flicker), and DXGI
declines a BGRA8 request on an HDR display — so `is_hdr=false` does not mean SDR capture.
- **`src/capture/dda.rs` — real `DdaCapturer`:** `IDXGIOutput5::DuplicateOutput1` with explicit format (FP16 for HDR sessions so the shim's FP16→P010 path is reused; BGRA8 SDR), falling back to `IDXGIOutput1::DuplicateOutput`. Output selection: match `DXGI_OUTPUT_DESC.DeviceName` against the session's GDI target (in true-headless the VDD IS the console primary, so the secure desktop renders on it), else the desktop-primary output, else first attached. `sync_thread_desktop()` (= Sunshine `syncThreadDesktop`: `OpenInputDesktop(GENERIC_ALL)`+`SetThreadDesktop`) runs before every duplication attempt — best-effort until 2c.
  - **Device topology:** duplication must run on the output's adapter. Same-LUID as the encoder (physical monitor on the NVIDIA GPU) ⇒ duplication on the encoder's own device, GPU-side `CopyResource` into a stable cache — zero-copy into NVENC (WGC parity). Different adapter (VDD's IddCx adapter / iGPU monitor) ⇒ private dup device + staging Map→`UpdateSubresource` bounce through system RAM — slow but only lives seconds at UAC-prompt duty cycle; logged once.
  - `AcquireNextFrame(0)`: WAIT_TIMEOUT⇒None, ACCESS_LOST⇒`access_lost` flag + dup dropped (manager restores or swaps back); `ReleaseFrame` immediately after the copy (a held frame blocks the compositor's next present).
  - **Documented limitation:** DDA doesn't composite the cursor (separate pointer metadata) — cursor is invisible during a secure-desktop interlude; clicks/motion still work. Cursor merge = possible later polish (Sunshine blends the shape buffer manually).
- **`DesktopManager` swap (`capture/mod.rs`):** owns ONE D3D11 device for the process lifetime (every backend it builds — including WGC sessions rebuilt after a DDA interlude via new `WgcCapturer::new_on_device` — binds to it, so the shim never sees a foreign-device texture; `new_excluding` now delegates to it). `maybe_swap_backend()` (once per capture-loop iteration, two atomic loads steady-state): WGC+Secure⇒`swap_to_dda`, DDA+Default⇒`swap_to_wgc`, DDA+ACCESS_LOST while still Secure⇒in-place restore. 5 s cooldown after failed DDA activation (expected `E_ACCESSDENIED` until 2c ⇒ stays on WGC, client sees last frame frozen = exactly pre-Phase-2 behaviour, never worse), 1 s cooldown on WGC-restore races. `rebind()` records target/is_hdr (swap-back memory) and routes: interactive desktop ⇒ always lands on WGC (heals a stale DDA latch); secure desktop ⇒ retargets the live duplication.
- **lib.rs migrated to `DesktopManager`** (trait `DesktopCapture` in scope): all `capturer.width/height/origin_x/origin_y/device` field accesses → accessor methods; swap check in the frame loop gated on `client_connected` — on swap: resized ⇒ `recreate_encoder_for_capture` (extracted from `rebind_capture_and_encoder`, shared), same-size ⇒ `enc.request_idr()` so the client decodes from the first swapped frame; input rect re-synced either way.
- Zero warnings; 10/10 tests pass; release build clean.
- **Live validation (needs a stream):** UAC prompt mid-stream ⇒ expect `WGC → DDA` attempt, `E_ACCESSDENIED` + stay-on-WGC (until 2c), clean `DDA → WGC`-path no-op on dismissal; confirm no encoder glitch on prompt dismissal, and `/resume`+HDR sessions unaffected by the manager migration.

### [RESOLVED & LIVE-VALIDATED - 2026-08-11] 15.2c-impersonation — secure-desktop capture via thread impersonation (2026-07-10)
**NOT AN ACTIVE ITEM — do not re-propose.** The capture test passed live on 2026-07-10 and again
across the Phase 16 lock-screen work; "capture-test pending" is stale.
- **CRITICAL FINDING (live):** running the whole host as SYSTEM-in-session (Sunshine's model) **breaks WGC** — `WgcCapturer::new` fails with `0x80070424` (ERROR_SERVICE_DOES_NOT_EXIST: WGC's WinRT/broker infra requires a real interactive USER, not SYSTEM). Sunshine gets away with SYSTEM because its primary backend is DDA; Nova's is WGC (for HDR). So host-as-SYSTEM is NOT viable for Nova. Confirmed: elevated USER token is ALSO denied `SetThreadDesktop(Winlogon)`/`DuplicateOutput` (E_ACCESSDENIED) — the secure desktop admits only SYSTEM.
- **Resolution — split identity:** host runs as the elevated USER (WGC/HDR/audio all work), and only the DDA capture thread assumes a SYSTEM **impersonation** token for the secure-desktop grab:
  - `service.rs`: host spawned with the elevated USER token (reverted from the SYSTEM-in-session attempt). Additionally `create_inheritable_system_token()` duplicates the service's own LocalSystem token as an **inheritable impersonation token** and passes its handle value to the host via `--system-token <n>` (child inherits the handle at the same value; `bInheritHandles=true`). `set_system_impersonation_token`/`system_impersonation_token` (AtomicIsize) store it host-side.
  - `bin`: `--system-token <n>` arm stashes the handle then runs the host normally (shared `run_host()`).
  - `lib.rs run()`: parses clap from a **filtered** arg list (strips `--system-token`+value) — clap aborts on unknown args otherwise.
  - `dda.rs`: `SecureDesktopGuard` (RAII) = `ImpersonateLoggedOnUser(system_token)` + `OpenInputDesktop`+`SetThreadDesktop(input desktop)`, held for the DDA session in `DdaCapturer.desktop_guard`; drop reverses both (reattach original desktop → close input desktop → `RevertToSelf`). `DdaCapturer::release()` drops the guard; `try_restore`/`rebind` release before rebuilding (no double-impersonation stack).
  - `mod.rs`: `swap_to_wgc` + the session-rebind DDA→WGC path call `d.release()` BEFORE `WgcCapturer::new_on_device` — WGC creation fails while the thread is impersonating SYSTEM / on the secure desktop.
- **Logging fix (load-bearing for diagnosis):** the service and host both opened `nova.log` with `FILE_SHARE_READ` only → the host got a sharing violation and ran with ALL logging silently discarded (invisible crash cause). Now: service → `nova-service.log` (`init_service_logger`), host → `nova.log`, both opened `FILE_SHARE_READ | FILE_SHARE_WRITE`.
- **Self-kill fix:** `--install-service`/`--install`/`--uninstall` ran `taskkill /F /IM nova-server.exe` which killed the installing process itself (install self-terminated before `CreateServiceW`). Now `kill_other_nova_instances()` = `taskkill … /FI "PID ne <self>"`.
- **Live iteration (2026-07-10), three sequential blockers found + fixed:**
  1. Host-as-SYSTEM breaks WGC (0x80070424) → host runs as elevated USER, DDA thread impersonates SYSTEM (above).
  2. Session-0 SYSTEM token denied `OpenInputDesktop`(secure) → `create_inheritable_system_token(session_id)` now `SetTokenInformation(TokenSessionId)`-retargets the token to the console session (SYSTEM-in-session-N), matching Sunshine. After this, OpenInputDesktop SUCCEEDS under impersonation.
  3. `SetThreadDesktop(Winlogon)` failed `0x800700AA` ERROR_BUSY — the main capture thread has windows/hooks (COM/WGC message windows), and SetThreadDesktop refuses any thread with windows. **Fix: dedicated capture thread.**
- **Final DDA architecture (`dda.rs` rewritten, dedicated-thread model):** `DdaCapturer::new` spawns thread `nova-dda-secure`. That FRESH thread (no windows ⇒ SetThreadDesktop works): `ImpersonateLoggedOnUser(system_token)` → `OpenInputDesktop`+`SetThreadDesktop(Winlogon)` → creates its OWN D3D11 device on the output's adapter → `DuplicateOutput1` → acquire loop copying each frame into a CPU staging buffer → shared `Mutex<Option<CpuFrame>>`. The MAIN thread's `try_get_frame` `take`s the CPU frame and `UpdateSubresource`s it into an encoder-device cache texture (only the main thread ever touches the encoder device context — no cross-thread D3D). Thread exit auto-releases impersonation + desktop association, so the main thread's identity/desktop are NEVER touched and WGC is unaffected. `new()` blocks ≤3 s for the thread to report duplication-created (Ok geometry) or Err (→ manager cooldown, stays WGC). `release()` = stop+join; `mod.rs` swap-back calls it before building WGC. Also fixed: clap in `run()` parses a filtered arg list (strips `--system-token`); logger split (service→nova-service.log, host→nova.log, both FILE_SHARE_READ|WRITE); `kill_other_nova_instances()` self-exclude.
- **CONFIRMED WORKING LIVE (2026-07-10):** stream + Ctrl+Alt+Del → the Windows secure screen is VISIBLE on the Moonlight client. Log shows `🔐 DDA capture thread: impersonating SYSTEM=true, attached to input desktop=true` → `✅ DDA duplication active` → `🔀 WGC → DDA (secure desktop active)` → clean `🔀 DDA → WGC (interactive desktop restored)` on dismissal. NovaService set back to AUTO_START. Phase 15 secure-desktop capture is DONE.
- **Tray "Quit" under the service (fixed):** the service respawns the host on exit by design, so a user Quit would just relaunch. Fix: the tray-Quit path (`lib.rs` `shutdown_rx` arm) calls `service::request_service_stop()` (`sc stop NovaService`) BEFORE its graceful teardown, so the worker won't respawn; the service worker then grace-waits `HOST_GRACEFUL_EXIT_MS` (6 s) for the host to finish its own display/audio teardown before force-terminating. No-op when not launched by the service.

### [RESOLVED & LIVE-VALIDATED - 2026-08-11] 15.2c — thin SYSTEM launcher service (launcher plumbing)
**NOT AN ACTIVE ITEM — do not re-propose.** The service IS the deployment now and is the only way
Nova starts since Phase 16 — it supervises the Master/Worker split on every boot. The "CRITICAL
live-validation items" list below is answered: the elevated user token does NOT permit
`SetThreadDesktop(Winlogon)` (hence the SYSTEM impersonation token, 15.2c-impersonation), no extra
privileges were needed for `CreateProcessAsUserW`, and the graceful cross-process stop plus the
single-instance mutex both landed in 15.5.
- **`src/service.rs`** — no separate binary; the service is a MODE of `nova-server.exe` (smaller footprint, no duplicated deps). Subcommands (bin/nova-server.rs): `--service` (SCM dispatcher entry), `--install-service`, `--uninstall-service`. Hand-rolled with the `windows` crate (consistent with the rest of the codebase, zero new crates).
  - **SCM plumbing:** `StartServiceCtrlDispatcherW` → `service_main` (registers `handler_ex`, creates stop[manual-reset]/wake[auto-reset] events, reports START_PENDING→RUNNING, runs worker, reports STOPPED). Control handler accepts STOP/SHUTDOWN (⇒ signal stop) + SESSIONCHANGE (⇒ wake). Global SCM state (status handle, event handles) in `AtomicIsize` because the SCM callbacks are bare fn-pointers with no owned user-data slot.
  - **Worker** keeps exactly ONE host alive in the active console session: `WaitForMultipleObjects([stop, wake], 2000ms)` reconcile loop — spawns if none/exited; on console-session change (fast user switch / RDP, `WTSGetActiveConsoleSessionId` differs) terminates the old-session host and respawns in the new one; on stop, terminates the host.
  - **Token/spawn (the whole point):** `WTSQueryUserToken(session)` → filtered user token → `GetTokenInformation(TokenElevationType)`; if `TokenElevationTypeLimited`, `TokenLinkedToken` → full elevated token → `DuplicateTokenEx(TokenPrimary)` → `CreateEnvironmentBlock` (user env) → `CreateProcessAsUserW` with `lpDesktop="WinSta0\\Default"`, `CREATE_UNICODE_ENVIRONMENT`. Using the elevated linked token means the requireAdministrator host starts with NO UAC prompt, matching the task's HighestAvailable. RAII `HandleGuard`/`ScHandleGuard` close every token/SC handle.
  - `install_service` registers LocalSystem + AUTO_START and **removes the scheduled task first** (the two must never both spawn a host); idempotent on ERROR_SERVICE_EXISTS. `uninstall_service` stops+deletes, idempotent.
- **Idempotent install (upgrade-safe):** on `ERROR_SERVICE_EXISTS`, `install_service` updates the binary path in place via `ChangeServiceConfigW` (race-free — no delete/recreate churn), so a reinstall to a different directory re-points correctly. `--install-service` also runs the Ghost Protocol stale-DLL purge (parity with the task installer).

### [RESOLVED & LIVE-VALIDATED - 2026-08-11] 15.2c installer migration — service is the default deployment
**NOT AN ACTIVE ITEM — do not re-propose.** Live since the 2026-07-13 redeploy; every install on
the dev box has gone through this path.
- **`nova.iss` migrated** from scheduled-task to service:
  - `[Run]`: devcon install → `nova --install-service` (registers NovaService, removes the task) → `sc start NovaService` (starts it now; the service spawns the host into the installer's own console session — exercises the real production path, not a one-off direct launch).
  - `[UninstallRun]`: `--uninstall-service` (stop+delete) → `--uninstall` (task belt-and-suspenders for upgraded/fallback boxes) → taskkill → devcon remove.
  - **`[Code] PrepareToInstall` upgrade guard** (runs before `[Files]`): `sc stop NovaService` + `schtasks /end` + `taskkill` + 1.5 s settle, so the running host releases its lock on nova-server.exe / nova_shim.dll before the copy — without this, upgrades hit the "files in use / reboot" path.
- **Task path is the documented fallback**, still fully functional in the binary (`--install`/`--uninstall`) for environments that don't want a service — but it does NOT grant secure-desktop capture (no SYSTEM token). Recorded in the `.iss` header comment.
- `cargo check` clean (lib+bin); installer not compiled here (needs Inno Setup on the build box).
- New `windows` features (bindings only): `Win32_System_Services`, `Win32_System_RemoteDesktop`, `Win32_System_Environment`.
- `cargo check` (lib+bin) clean, 10/10 tests, release build clean.
- **CRITICAL live-validation items (target hardware):** (1) does the elevated user token actually permit `SetThreadDesktop(Winlogon)` for real DDA secure-desktop capture? If not, the refinement is to run the CAPTURE THREAD under the service's SYSTEM token (host stays user-session for DWM/WGC). (2) `CreateProcessAsUserW` may need `SeAssignPrimaryTokenPrivilege`/`SeIncreaseQuotaPrivilege` explicitly enabled on the service token — add if it returns ERROR_PRIVILEGE_NOT_HELD. (3) host graceful shutdown on service STOP currently uses `TerminateProcess` (the host self-heals display on next boot + its own OS-shutdown hooks fire on real shutdowns; a cross-session graceful signal is a possible refinement). (4) consider a single-instance named-mutex guard in the host so task+service overlap can't double-launch.
- **VDD + secure desktop note (from 15.2a design):** in true-headless the VDD is the console primary and the secure desktop renders on it — DDA duplicates the VDD output (cross-adapter path). With physical displays active, DDA duplicates the physical primary. Both degrade gracefully; document exact behaviour after live validation.

### Edge cases to keep in view (Phase 2 testing)
Fast user switching, multi-monitor primary selection, device removal DURING a desktop switch, VDD-active-vs-secure-desktop mismatch, and the `/resume` zombie-session overlap (already handled for control/video via session generations — audio must join that model).

---

## Phase 14 — Per-client cert trust, ghost-monitor cleanup, emergency display restore (2026-07-06)

Phase 14 closes three architectural lifecycle holes (Apollo-parity, referenced against `C:\Apollo-0.4.6\src\nvhttp.cpp` / `main.cpp`). Not yet live-validated with a Moonlight client — all paired devices must RE-PAIR (nova_paired.json entries without a cert are dropped at load).

### 14.1 — Strict per-client pairing (`src/pairing.rs`)
- **Bug:** pairing state was keyed by `uniqueid` alone and HTTPS 47984 did no client-cert auth (`with_no_client_auth`). moonlight-qt and derived clients hardcode `uniqueid=0123456789ABCDEF`, so once ANY device paired, every Moonlight client appeared paired ("global open"), and all devices resolved to one stored name.
- **Fix — the client TLS certificate is now the device identity:**
  - `nova_paired.json` v2: keyed by SHA-256 fingerprint of the client cert DER — `{ "<fp>": { "name", "uniqueid", "cert": "<hex-PEM>" } }`. Legacy cert-less entries dropped at load with a re-pair warning; fingerprints recomputed from the stored cert at load (a hand-edited key cannot remap trust).
  - 47984 now REQUIRES a client cert (`AcceptAnyClientCert` verifier = Sunshine's `SSL_VERIFY_PEER|SSL_VERIFY_FAIL_IF_NO_PEER_CERT`): any self-signed cert passes the handshake, but the TLS CertificateVerify signature is verified for real (key possession), then the accept loop matches the peer cert fingerprint against the trust store → per-connection `VerifiedClient` (Apollo `get_verified_cert`). Unmatched ⇒ every request on that connection is 401 XML ("The client is not authorized").
  - Endpoint gating: HTTP 47989 serves ONLY `/serverinfo` (limited: PairStatus=0, currentgame=0), `/pair`, `/ping`; all else 404. `/applist`, `/appasset`, `/launch`, `/resume`, `/cancel`, `/unpair` are HTTPS+verified only. `/unpair` removes the REQUESTING device's own cert entry (uniqueid-keyed unpair would let one client unpair everyone).
  - Pairing handshake hardened to Apollo's `fail_pair` model: phase-order enforcement (out-of-order kills the session), `clientcert` required at getservercert, and BOTH final MITM checks implemented: `same_hash` (SHA-256(serverchallenge‖client-cert-sig‖secret) vs the hash committed in serverchallengeresp) and RSA-PKCS1-SHA256 verification of the secret signature via `rustls-webpki` `EndEntityCert::verify_signature` (Apollo `crypto::verify256`). Wrong PIN / MITM ⇒ `paired=0`, nothing persisted.
  - New direct dep `rustls-webpki` (already in tree via rustls — zero new compiled code).
  - Regression tests `pairing::tests`: base64↔PEM round-trip, hex-PEM→DER, store round-trip + legacy migration + tampered-key healing.

### 14.2 — Device identity + phantom monitor cleanup (`src/pairing.rs`, `src/virtual_display.rs`)
- `/launch`/`/resume` take `device_name` from the connection's verified cert — never from the shared uniqueid — so each device's virtual-monitor rename shows ITS pairing name (Pixel vs Hisense fixed).
- **Ghost monitors:** every `DICS_ENABLE` cycle spawns a fresh `MONITOR\MTT1337` monitor child devnode; the disable leaves the old one behind as a hidden non-present ("phantom") device — verified live on this box via `Get-PnpDevice -Class Monitor`. New `cleanup_phantom_monitors()`: enumerates monitor-class devnodes WITHOUT `DIGCF_PRESENT`, filters hardware-ID == `MONITOR\MTT1337`, presence-checks via `CM_Get_DevNode_Status` (phantom ⇒ ≠ CR_SUCCESS), removes via `SP_REMOVEDEVICE_PARAMS` + `DIF_REMOVE` (the devcon removePhantoms dance). Physical monitors' phantom entries are never touched. Runs in `deactivate_after_stream` (after the devnode disable) and as a boot sweep in `ensure_enabled_at_boot`. (Apollo avoids this class of bug because SudoVDA destroys its monitor object per session; MttVDD needs the SetupAPI sweep.)

### 14.3 — Emergency display restore on process death (`src/virtual_display.rs`, new `src/shutdown.rs`)
- **Bug:** tokio's console-ctrl handlers cover console paths (its handler parks the thread for CLOSE/LOGOFF/SHUTDOWN so `run()`'s teardown can finish), but the tray thread owns windows ⇒ on logoff/shutdown Windows delivers WM_QUERYENDSESSION/WM_ENDSESSION and may TERMINATE the process as soon as its windows answer — before any teardown runs. Result: headless topology stuck in the CCD DB, black physical monitor until Phase 13.2's boot healing repairs it at the NEXT boot.
- **Fix (Sunshine `SessionMonitorWindowProc` + `ConsoleCtrlHandler` parity — both funnel into one synchronous, claim-once restore):**
  - `EMERGENCY_SNAPSHOT` static (saved topology + VDD GDI name + audio endpoint), armed by `activate_for_stream`, disarmed by `deactivate_after_stream`. `virtual_display::emergency_restore_for_shutdown()`: `restore_topology` (error-87 path falls back to `SDC_FORCE_MODE_ENUMERATION`) → 250 ms DWM settle → `DICS_DISABLE` devnode → restore default audio endpoint. Idempotent (`Mutex<Option>::take` claim); the graceful teardown skips its own restore if the emergency already ran (`EMERGENCY_FIRED`).
  - `shutdown::install_console_hook()` — registered AFTER tokio's watchers (handlers run LIFO ⇒ ours first): CLOSE/LOGOFF/SHUTDOWN ⇒ synchronous emergency restore, then chain to tokio's handler so the graceful teardown also runs. Plain CTRL_C passes through untouched.
  - `shutdown::spawn_session_monitor()` — dedicated thread owning an invisible top-level window (`NovaSessionMonitorClass`; NOT message-only — HWND_MESSAGE windows never receive ENDSESSION), `SetProcessShutdownParameters(0x100, SHUTDOWN_NORETRY)` (low level ⇒ notified after ordinary apps, so the restore is the last word on topology). WM_ENDSESSION(wParam=TRUE) ⇒ blocking emergency restore before returning.

### 14.4 — HDR10 + 120 Hz negotiation fixes (2026-07-08) — CONFIRMED WORKING live (Xbox 4K@120 HEVC Main10/HDR10)
- **HDR bug:** `ServerCodecModeSupport=259` (0x103) was built on a wrong SCM bit map. Correct map (moonlight-common-c Limelight.h): H264=0x1, HEVC **Main8**=0x100, HEVC **Main10**=**0x200** (0x2 = H264_HIGH8_444, unsupported). With no 0x200 bit, moonlight-common-c NEVER sets `dynamicRangeMode:1` in ANNOUNCE — every client silently declined HDR (live log: `/launch hdrMode=1` + `clientSupportHevc:1` but `dynamicRangeMode:0`). Fix: advertise **0x301** (lib.rs `codec_mode_support`). Phase 14.1's HTTPS/serverinfo path forwards it unchanged.
- **120 Hz bug:** `force_resolution` set `targetInfo.refreshRate={120000,1000}` but left `targetInfo.Anonymous.modeInfoIdx` pointing at the OLD target-mode entry (60 Hz videoSignalInfo). With `SDC_ALLOW_CHANGES`, Windows silently kept 60 Hz while returning success — log claimed `@120Hz` but live CIM query showed the VDD at 4K@60, so WGC delivered max 60 unique fps into the "120fps" stream. Fix: invalidate the target-mode index (`0xffffffff` = DISPLAYCONFIG_PATH_MODE_IDX_INVALID, Sunshine libdisplaydevice pattern) so SetDisplayConfig derives a fresh target mode honoring the path's refreshRate; new `query_ccd_target_refresh()` reads back the COMMITTED refresh after apply and logs `(committed NHz)` / a ⚠️ on mismatch — no more false-success.
- **Log fix:** the connect-time `📐 Encoder:` line printed `enc_name` captured BEFORE the ANNOUNCE-driven codec switch (showed "h264" for actual-HEVC sessions). Now prints the live `enc.config.codec`.
- Note: Xbox Moonlight (moonlight-xbox-dx) on this network reports `clientSupportHevc:1` and decodes 4K@120 HEVC Main10 fine — the old "1.18.0 has no HEVC" note below is stale for this device (kept for the H264 Level 5.2 cap rationale).

### Task 3/Task 4 audit result (no code change needed)
- **HDR10 auto-activation on `/launch hdrMode=1`** — already implemented (Phase 13.1): pre-activation `force_hdr_reconnect_cycle()` + 2 s FP16 settle + FP16 WGC rebind during the /launch→PLAY gap; P010/HEVC-Main10 NVENC recreated when ANNOUNCE confirms `dynamicRangeMode=1`. The historical "starts SDR until the user toggles HDR" symptom was the missing installer elevation (fixed in 13.1).
- **Clean boot hook** — `--install` already registers exactly one `NovaServerBoot` scheduled task via Task XML (`InteractiveToken` ⇒ Session 1, `HighestAvailable`, logon trigger + 5 s delay) and sweeps legacy task names; the only registry write (VDDPATH) is read-first/write-only-if-different — no per-run registry spam exists.

---

## Phase 13 — /resume + frameIndex fixes (2026-07-03/05)

Phase 13 fixes (a) the "black screen → ~10 s → Moonlight says reduce your bitrate" failure that became 100% reproducible with the release build on a clean network — **confirmed fixed, streaming works** — and (b) /resume kicking the client back to the app list when Moonlight was quit without disconnecting (Xbox behavior).

### Phase 13.2 — Boot VDD isolation "error 87" fix (2026-07-05):

**Symptom:** on a fresh install / first boot Nova took over the physical desktop and ran headless immediately, before App 5 was ever launched (blank host screen; you could still pair blind over Moonlight). The boot log showed `Atomic VDD isolate+restore failed (… error 87) — falling back to deactivate-only` immediately followed by `ccd_deactivate_vdd_path also failed (… error 87)` — so the VDD was never removed from the active topology at boot and stayed the primary display.

**Root cause:** when the CCD database has the persisted "true headless" topology saved from a previous stream (VDD primary, physical paths inactive — the state an unclean shutdown mid-stream leaves behind), the devnode-enable at boot restores THAT topology, making the VDD the only active display. Both `ccd_isolate_vdd_and_restore_primary` and `ccd_deactivate_vdd_path` then tried to deactivate the VDD's path while it was the *sole* active path → a supplied config with zero active displays, which `SetDisplayConfig` rejects with `ERROR_INVALID_PARAMETER` (87). They also queried `QDC_ALL_PATHS`, whose per-(source×target)-permutation entries are independently 87-prone.

**Fix (`src/virtual_display.rs`):** both isolate helpers now query `QDC_ONLY_ACTIVE_PATHS` (the exact committed topology — round-trips reliably, same as `force_resolution`), and when the VDD is detected as the only active display they first re-light the physical outputs via new `extend_topology_and_wait_for_physical` (`SDC_TOPOLOGY_EXTEND`, then poll `query_active_topology` until a non-VDD active path appears, re-resolving the VDD's possibly-renumbered GDI name via `find_vdd_attached_to_desktop`), then deactivate the VDD path on the fresh topology and `SDC_SAVE_TO_DATABASE` the healed "physical primary, VDD inactive" state so the next boot starts clean. New `path_is_device` helper dedups the GDI-name match. **Confirmed 2026-07-05:** boot log now shows `\\.\DISPLAY9 dormant — physical display(s) restored to primary position`, no error 87, physical `\\.\DISPLAY1` remains primary at (0,0); VDD only activates on App 5.

### Phase 13.1 — Install & driver preflight (2026-07-05):

**Installer elevation fix (`nova.iss`):**
- **Root cause of "auto-runs without admin":** the final "Launch Nova now" `[Run]` entry used `postinstall` without `runascurrentuser` — Inno Setup deliberately runs postinstall entries as the ORIGINAL unelevated user. Unelevated, the VDD devnode enable (SetupAPI `DICS_ENABLE`) and HDR10 Advanced Color switching fail silently → no virtual monitor, no HDR, black stream. The HDR10-on-VDD auto-enable itself was already implemented (pre-activation + connect-time `set_active_display_hdr(true)` when the client's ANNOUNCE confirms `dynamicRangeMode=1`) — it was the missing elevation that broke it on installed copies.
- **Fix:** `runascurrentuser` added to that entry — Nova now inherits the installer's interactive admin token, matching the elevation the `NovaServerBoot` task provides at every logon. (The manifest embedded via build.rs already declares `requireAdministrator`; RT_MANIFEST is compiled into the exe by rc.exe, so manual launches also elevate.)

**Elevation guard (`src/lib.rs`):**
- Startup preflight logs "🛡️ Elevated token confirmed" or a loud ❌ + on-screen MessageBox (background thread, non-blocking) when running unelevated — an unelevated start can otherwise only fail silently with a black screen. Uses `IsUserAnAdmin()` (Win32_UI_Shell, already a dependency).

**ViGEmBus (virtual Xbox 360 controller) preflight (`src/input.rs`, `src/lib.rs`):**
- `input::check_vigem_driver_at_startup()` — background thread probes `vigem_client::Client::connect()`. If the driver is missing: Yes/No MessageBox offering to download + run the official installer (pinned `ViGEmBus_1.22.0_x64_x86_arm64.exe` from nefarius/ViGEmBus GitHub releases, via the same PowerShell `Invoke-WebRequest` pattern as the RetroArch bootstrap). Download failure falls back to opening the releases page in the browser.
- Declining writes `vigem_install_declined.flag` next to the exe so the logon-autostart doesn't nag every boot (delete the flag to be asked again). The missing driver is still logged each start.
- `GamepadManager` connects per-session, so a mid-run install works on the next stream without restarting Nova.

### Phase 13 changes (2026-07-03):

**Zombie-proof /resume (`src/control.rs`, `src/pairing.rs`, `src/rtsp.rs`):**
- **Symptom:** quit Moonlight on Xbox mid-stream (no ENet disconnect is ever sent), reopen, tap Resume on app 5 → full RTSP handshake succeeds but the client waits on a dead session and bails back to the app list after ~7 s. Quit-app + relaunch worked; resume never did.
- **Root cause (two layers, from the 7/3 log):**
  1. The old session's ENet control peer lingers as a zombie until its 10–30 s timeout, which lands right after the /resume PLAY; `handle_event`'s Disconnect arm indiscriminately set `streaming_active=false`, tearing down the freshly resumed session. With `peer_limit: 1` the new control connection also couldn't even land until the zombie died.
  2. Deeper: /resume never restarted the session state machine at all — lib.rs's session-start block is gated on `!client_connected`, which was still true from the zombie session, so the new rikey/codec/audio were never applied ("Moonlight connected" never fired).
- **Fix:**
  - `ClientInfo.session_generation: u64` — bumped by every /launch **and** /resume (pairing.rs).
  - /launch and /resume now both arm the session with `streaming_active=false` (until PLAY) and reset `cancelled`/`hdr_mode_sent`/`dynamic_range_mode`/`bit_stream_format`. The capture loop therefore suspends a still-connected zombie session immediately and latches the new session cleanly at PLAY — new rikey, codec renegotiation, audio restart all run. Only /launch resets `activated` (resume reattaches to the live VDD with no topology flicker).
  - control.rs: `peer_limit: 2` so the resume's control connection lands instantly beside the zombie; every Connect stamps the peer with the current session generation and evicts all other peers via `Peer::reset()` (immediate slot free, no Disconnect event); the Disconnect arm ignores any peer whose stamp ≠ current generation ("stale peer — ignoring") — only the live session's peer can end the session.
- Also fixes the latent launch-over-zombie bug where pre-activation was skipped because `streaming_active` was still true from the dead session.

**RTP frameIndex must start at 1 (`src/rtp.rs`):**
- **Symptom:** full handshake succeeds, HEVC frames flow at the negotiated bitrate, but the client renders nothing, sends zero loss-stats and zero IDR re-requests, and terminates after ~10 s with `ML_ERROR_NO_VIDEO_FRAME` ("Your network connection isn't performing well. Reduce your video bitrate…").
- **Root cause:** `RtpSender.frame_index` started at 0. moonlight-common-c (`VideoDepacketizer.c`) initializes `nextFrameNumber = 1` and discards any packet with `isBefore32(frameIndex, nextFrameNumber)` — so Nova's session-start forced IDR (frame 0) was **always** discarded by every Moonlight client. Subsequent P-frames are dropped ("Waiting for IDR frame"), and the client only calls `LiRequestIdrFrame()` when `waitingForNextSuccessfulFrame` is also set — which requires a mid-frame packet loss. On a loss-free link the recovery never fires → permanent black screen.
- **Why it ever "worked":** every previously working session (incl. the Phase 12 validation on 7/2) started only because early WiFi packet loss tripped the client's recovery IDR request (visible in the 7/2 debug log as a second "client requested IDR frame" ~350 ms in). The slower debug-build pacing made loss likely; the release build's clean delivery removed the loss and exposed the bug deterministically.
- **Fix:** `frame_index` starts at 1 in `RtpSender::new()` and `reset()` — Sunshine parity (`video.cpp: int frame_nr = 1`). Regression test `first_frame_carries_frame_index_1_and_reset_restarts_at_1` locks the wire format (first frame = index 1, restarts at 1 after session reset).
- Also fixed: `#[cfg(test)]` GDI import list was missing `CDS_SET_PRIMARY` + `DM_POSITION` — `cargo test` had been broken since the Phase 12 import cleanup.
- **Status: CONFIRMED WORKING 2026-07-03** — user reports streaming works perfectly (Xbox 4K@120 H264/SDR and Android 720p HEVC sessions in the log).

## Phase 12 complete — IddCx CCD-Native VDD Resolution Fix (2026-07-02)

All previous phases (1–11) confirmed working. Phase 12 fixes VDD resolution not snapping to client-requested dimensions when using the MttVDD IddCx driver (resolution was stuck at native 2560×1440 regardless of Moonlight's requested mode).

### Phase 12 changes (2026-07-02):

**CCD-native VDD resolution (`src/virtual_display.rs`):**
- **Root cause:** MttVDD is an IddCx driver. `ChangeDisplaySettingsExW` always returns `DISP_CHANGE_FAILED (-1)` on IddCx; `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)` always returns 0×0. All legacy GDI mode-set APIs are no-ops against IddCx.
- **`force_resolution` rewritten** to use `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)` + `SetDisplayConfig(SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_APPLY | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE)`. Modifies `DISPLAYCONFIG_SOURCE_MODE.width/height` and `DISPLAYCONFIG_PATH_TARGET_INFO.refreshRate` in-place before committing. Apollo-pattern refresh rate formula: `{Numerator: refresh_hz * 1000, Denominator: 1000}`.
- **`wait_for_display_resolution` rewritten** to poll `query_ccd_source_size` (CCD) instead of `EnumDisplaySettingsW` (broken for IddCx). Times out after 3 s, proceeds anyway with a warning.
- **`query_ccd_source_size` new helper:** scans `QDC_ONLY_ACTIVE_PATHS` for the named GDI device, matches the source mode entry by adapter LUID + source ID, returns `(width, height)`.
- **SDC_TOPOLOGY_EXTEND settle loop fixed:** was polling `EnumDisplaySettingsW` (always 0×0 on IddCx). Now polls `find_vdd_attached_to_desktop()` (`DISPLAY_DEVICE_ATTACHED_TO_DESKTOP` flag via `EnumDisplayDevicesW`) — set by DWM exactly when the device is live in the active topology.
- **GDI imports moved to `#[cfg(test)]`:** `ChangeDisplaySettingsExW`, `EnumDisplaySettingsW`, `CDS_*`, `DEVMODEW`, `ENUM_CURRENT_SETTINGS` — no longer used in production code path. Zero unused-import warnings.
- **Confirmed working** (2026-07-02): VDD snaps to 1280×720@60Hz, NVENC rebinds at 720p, HEVC stream at 7.5 Mbps client-negotiated, video loads in Moonlight without "reduce bitrate" error.

**Known remaining issues:**
- ~~`ccd_isolate_vdd_and_restore_primary error 87`~~ — **fixed in Phase 13.2** (2026-07-05). Root cause was querying `QDC_ALL_PATHS` and trying to deactivate the VDD while it was the sole active display; both isolate paths now use `QDC_ONLY_ACTIVE_PATHS` and re-light physical outputs via `SDC_TOPOLOGY_EXTEND` first. See the Phase 13.2 section at the top.

---

All previous phases (1–10) confirmed working. Phase 11 delivers static-desktop Video Encode flatline (0% GPU utilisation matching Apollo/Sunshine), per-frame heap elimination in the RTP hot path, MMCSS audio scheduling, process power-throttling exemption, DSCP EF socket tagging, dynamic HDR luminance config, and thin-LTO binary hardening.

### Phase 11 changes (2026-06-25):

**Static-frame gate + IDR keep-alive (`src/lib.rs`):**
- `None =>` WGC branch no longer re-submits cached texture to NVENC every frame interval. NVENC hardware-idle on a static desktop → **0% Video Encode** in Task Manager, matching Apollo/Sunshine's flatline signature.
- `IDR_KEEPALIVE_INTERVAL = 1000 ms`: when the screen has been static, one forced IDR pulse per second keeps Moonlight's connection watchdog alive without engaging the encode engine.
- Gate: `client_connected && video_learned` — no encoding while no client is receiving.
- WGC `None` log spam reduced to first occurrence + every 300 frames (~5 s).

**`shim.cpp` hot-loop GetDesc() elimination:**
- `g_encWidth` / `g_encHeight` / `g_captureFmt` cached once in `InitColorConversion`, reset in `CleanupEncoder`. Eliminates per-frame COM `GetDesc()` round-trip from `EncodeFrame`. Removed the now-unused `vpSourceTexture` local.

**RTP shard-pool pre-allocation (`src/rtp.rs`):**
- `stream_buf: Vec<u8>` and `shard_pool: Vec<Vec<u8>>` added to `RtpSender` struct. Grow to session high-watermark and are reused/zeroed every frame. Eliminates ~36 `Vec::new()` + dealloc cycles per frame at 60–120 Hz.
- `send_packet` converted from method to free function to allow clean split-borrow access to `socket` and `shard_pool` simultaneously.
- Socket SO_SNDBUF raised from 4 MB to 8 MB (covers worst-case 4K IDR burst).

**MMCSS Pro Audio (`src/audio.rs`):**
- `AvSetMmThreadCharacteristicsW("Pro Audio")` registered on the WASAPI loopback capture thread immediately after `SetThreadPriority(TIME_CRITICAL)`. Matches Apollo/Sunshine. Elevates scheduler quantum and protects the audio thread from background preemption without REALTIME privilege.

**Process power-throttling exemption (`src/lib.rs`):**
- `SetProcessInformation(ProcessPowerThrottling, {ControlMask=1, StateMask=0})` at startup. Disables Windows 11 Efficiency Mode for the nova-server process — prevents E-core scheduling and CPU power-capping during active streaming.

**DSCP EF socket tagging (`src/rtp.rs`, `src/lib.rs`):**
- `socket2::set_tos(0xB8)` (DSCP EF = 101110 00, Expedited Forwarding) applied to both the video RTP UDP socket (port 47998) and the audio UDP socket (port 48000). Best-effort prioritisation honoured by DSCP-aware managed switches and Windows QoS Group Policy rules.

**Dynamic HDR luminance from `nova.toml` (`src/config.rs`, `src/encoder.rs`, `shim/shim.cpp`):**
- New `[hdr]` table in `nova.toml`: `max_luminance_nits` (default 1000), `max_cll_nits` (default 1000), `max_fall_nits` (default 400). BT.2020 primaries are standard constants; only luminance varies per panel.
- `encoder::set_hdr_metadata()` → `SetHdrMetadata()` FFI → `BuildHdrMetadata()` uses globals. Call injected in `lib.rs` immediately after `NovaConfig::load()`, before the first `Encoder::new()`.
- Operators can now tune HDR SEI to match their TV's actual spec (HDR600 / HDR1000 / HDR2000).

**Cargo release profile (`Cargo.toml`):**
- `[profile.release]`: `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`. Thin LTO gives ~90% of fat-LTO runtime benefit with ~10% of the link-time cost. Binary: **7.76 MB** exe + **0.08 MB** DLL.

---

### Working end-to-end (confirmed):
- Pairing (RSA/AES-ECB). **Critical:** `plaincert` must hex-encode the **PEM** bytes (not DER).
- RTSP handshake (port 48010), ENet control (UDP 47999), H.264 RTP + RS-FEC (UDP 47998), WASAPI→Opus audio (UDP 48000), mouse/keyboard/gamepad input, cursor compositing.
- **Universal VDD — but NOT app 1.** ⚠️ This line used to say "every Moonlight app routes through the Virtual Display Driver", and that is **wrong**: `app_launcher::uses_virtual_display` early-returns `false` for `APP_ID_DESKTOP` (app 1) **before** it ever consults `headless_for_all_apps`, so a Desktop session always mirrors the physical primary regardless of the setting. Apps 2/3/4/5 honour it (default `true`; set `false` to restrict headless mode to app 5 only). This cost a session's worth of hunting on the Xbox port — a client that wants its own monitor must ask for **app 5**, not app 1.
- **VDD hardware-disabled at boot (Phase 10):** `DICS_DISABLE` via SetupAPI leaves the devnode `CM_PROB_DISABLED` — invisible to DXGI, CCD, and PnP. Cannot steal primary on a graphics-stack crash or Safe Mode reboot. `activate_for_stream` calls `DICS_ENABLE` on client connect; `deactivate_after_stream` calls `DICS_DISABLE` on disconnect. `ensure_enabled_at_boot` cycles the devnode once to flush `vdd_settings.xml`, then disables it. CCD guard (`ccd_deactivate_vdd_path`) fires immediately after the devnode appears in GDI to prevent arrival-order primary hijack before `set_primary_display` runs.
- **Dynamic monitor naming:** after `activate_for_stream`, `SetupDiSetDeviceRegistryPropertyW(SPDRP_FRIENDLYNAME)` renames the VDD devnode to the connected client's paired name (e.g. "Xbox"), visible in Device Manager and Display Settings.
- **HDR10 pipeline:** WGC FP16 scRGB → typed-RTV pixel shaders → P010 BT.2020 PQ → HEVC Main10 NVENC. SEI (MDCV type 137 + MaxCLL type 144) injected manually via `seiPayloadArray`. VUI: BT.2020 / SMPTE ST 2084 / NCL / full-range.
- **Known limit:** Xbox Moonlight 1.18.0 reports `x-nv-clientSupportHevc:0`; H.264 decoder crashes at 4K@120fps (Level 5.2). Use 1080p@60fps or 1080p@120fps on Xbox.

---

### Phase 9 fixes (2026-06-23):

**Graceful shutdown / Dead Man's Switch:**
- `impl Drop for VirtualDisplay` — on any exit path (Ctrl+C, OS shutdown, logoff, panic), `deactivate_after_stream()` fires automatically, restoring physical monitors before the process dies.
- Explicit ordered teardown at the end of `run()`: `enc.cleanup()` → `vd.deactivate_after_stream()` → function returns. D3D texture references are freed before the VDD's CCD path is torn down.
- OS signals already handled via `tokio::signal::windows::ctrl_close/ctrl_shutdown/ctrl_logoff`.

**VDD boot isolation fix:**
- **Root cause:** `isolate_virtual_display_at_boot` used `ChangeDisplaySettingsExW(0×0)` which MttVDD rejects with `DISP_CHANGE_BADMODE (-2)`. The early-return meant the VDD stayed active in the CCD topology, was saved to the database, and became a monitor on every reboot.
- **Fix:** `ccd_deactivate_vdd_path()` — queries `QDC_ALL_PATHS`, clears `DISPLAYCONFIG_PATH_ACTIVE` on the VDD's path entry, applies with `SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES`. Mirrors the proven `deactivate_other_paths` pattern.

**Performance sweep (camera-pan stutter):**
- **REL mouse input:** `inject_mouse_move_rel` now sends raw wire deltas as `MOUSEEVENTF_MOVE` (no ABSOLUTE flag). The old path called `GetCursorPos` + 4×`GetSystemMetrics` per packet — 5 kernel transitions at 100–200 Hz during a camera pan. Games read relative input via `WM_INPUT / GetRawInputData`, not absolute cursor position.
- **RTP pacing:** `PACE_GAP` is now `300µs × (60 / fps)` — at 120fps it halves to 150µs, keeping total pacing overhead under 10% of the 8.33ms frame budget for large IDR frames.
- **Socket buffer:** UDP send buffer raised from 2MB to 4MB.
- **WGC miss sleep:** reduced from 2ms to 1ms in the `try_get_frame` None branch.

**`nova.toml` runtime config:**
- `serde` + `toml` crates added. `src/config.rs` defines `NovaConfig` with `StreamConfig`, `AudioConfig`, `NetworkConfig`.
- `nova.toml` auto-generated in the exe directory on first run with all defaults documented inline.
- Priority chain: **CLI arg → nova.toml → built-in default**. All `--width/--height/--bitrate/--codec/--fps/--fec` args now override config rather than hardcode defaults.
- Key fields: `bitrate_kbps`, `fps`, `codec`, `enable_hdr`, `headless_for_all_apps`, `fec_percentage`, `audio.endpoint_override`.
- `enable_hdr = true` bypasses `is_advanced_color_supported()` check — useful when HDRPlus is set in `vdd_settings.xml` but the CCD query is slow.

**Dynamic monitor naming:**
- `/launch` handler dumps all Moonlight parameters to `nova.log` (rikey redacted) for diagnostics.
- `uniqueid` from `/launch` is looked up in `nova_paired.json` to resolve the device's friendly name.
- `ClientInfo.device_name` carries the name through to `lib.rs`.
- `VirtualDisplay::rename_devnode(name)` calls `SetupDiSetDeviceRegistryPropertyW(SPDRP_FRIENDLYNAME)` after `activate_for_stream` succeeds.

**Headless mode toggle (`nova.toml`):**
- `headless_for_all_apps = true` (default) — all apps route through VDD.
- `headless_for_all_apps = false` — only App 5 activates headless; other apps stream the physical primary.
- `app_launcher::uses_virtual_display(app_id, headless_for_all)` implements the gate in both the pre-activation and connect-time paths.

**Installer — `nova.iss` (Inno Setup) + `nova-server.exe --install`:**
- `nova.iss` at project root. Bundles `nova-server.exe`, `nova_shim.dll`, and the full `VirtualDisplayDriver\` package.
- **`[Run]` step 1:** `devcon.exe install MttVDD.inf Root\MttVDD` — runs under the installer's live admin token. `WorkingDir` set to the INF directory so Windows PnP resolves `MttVDD.dll` and `mttvdd.cat`.
- **`[Run]` step 2:** `nova-server.exe --install` — registers the **`NovaServerBoot`** scheduled task via `schtasks /create /xml` with `<LogonType>InteractiveToken</LogonType>` + `<RunLevel>HighestAvailable</RunLevel>` + 5-second startup delay. Task runs in Session 1+ (never Session 0). Migrates/removes legacy task names. All child processes use `CREATE_NO_WINDOW`.
- **`[Run]` step 3:** `nova-server.exe` — launches Nova for this session.
- Build pre-requisite: copy `C:\VDD.Control.25.7.23\` → `<project root>\VirtualDisplayDriver\` before compiling the installer.
- Architecture-aware: x64 and ARM64 paths handled via `Check: IsARM64`.

**Dead code cleanup:**
- `UpdateCursorShape` / `UpdateCursorPosition` FFI declarations and Rust wrappers removed — superseded by WGC `SetIsCursorCaptureEnabled(true)` cursor compositing.
- `Direct3D11CaptureFrame` unused import removed from `capture.rs`.
- `CDS_NORESET` / `CDS_TYPE` moved to `#[cfg(test)]` (only used in `#[ignore]`d diagnostic tests).

---

### Deployment checklist:
```
target/release/nova-server.exe   ← main binary
target/release/nova_shim.dll     ← C++ encoder shim (must be alongside .exe)
```
- `nova.toml` is auto-generated on first run — no manual copy needed.
- `nova.log` is written to the exe directory — tail it for diagnostics.
- `nova_paired.json` persists across restarts — per-device trust store keyed by client-cert SHA-256 fingerprint (name + uniqueid + hex-PEM cert). Deleting an entry (or the file) un-pairs the device(s).

### Inno Setup build steps:
```powershell
cargo build --release
Copy-Item -Recurse "C:\VDD.Control.25.7.23" ".\VirtualDisplayDriver"
# Open nova.iss in Inno Setup Compiler → Compile
# Output: Output\NovaSetup-0.1.0.exe
```

---

### Tray UX (current state):
- Right-click context menu:
  - **Pair Device** — auto-opens two-field dialog on pairing request (triggered during `getservercert`); user also can pre-open via tray menu.
  - **Quit Nova** — graceful shutdown via `watch::Sender<bool>`.
- `global_pin: Arc<Mutex<(String, String)>>` — tuple of (PIN, device_name).
- `TrayCmd::OpenPairDialog` — new command that opens the dialog proactively from `getservercert`.

---

### Phase 10 fixes (2026-06-25):

**VDD On-Demand Lifecycle:**
- `ensure_enabled_at_boot`: cycles devnode to flush XML, calls `isolate_virtual_display_at_boot` (CCD DB consistent), then `DICS_DISABLE` — fully hardware-dormant. Returns `None` so WGC capturer binds physical primary.
- `activate_for_stream`: `DICS_ENABLE` before `wait_for_virtual_display_device_name`; immediate `ccd_deactivate_vdd_path` guard after GDI name acquired — prevents arrival-order primary steal; `SDC_TOPOLOGY_EXTEND` re-adds VDD as secondary only.
- `deactivate_after_stream`: `DICS_DISABLE` after `restore_topology` — devnode hardware-dormant between sessions.
- `VirtualDisplay::drop()` calls `deactivate_after_stream()` (existing) → also disables devnode on graceful shutdown.

**NVENC Quality Fixes (shim.cpp):**
- Cached `g_compositeSRV` — per-frame `CreateShaderResourceView` alloc eliminated from hot loop.
- `enableFillerDataInsertion=1` for H264+HEVC — prevents CBR QP oscillation on static frames ("pulsing text").
- `intraRefreshPeriod=fps, intraRefreshCnt=fps` — continuous rolling refresh; no off-gap between cycles.

**Congestion Control (encoder.rs / control.rs / lib.rs):**
- `STREAM_BITRATE_KBPS` + `CONGESTION_BITRATE_KBPS` atomics; `signal_congestion_reduction()` fires on `PT_LOSS_STATS` loss>0.
- Main loop: 2s cooldown, 20% cut on loss, 10%/5s ramp-back. `set_stream_bitrate_kbps()` tracks current CBR target.

**Thread Priority (lib.rs / audio.rs):**
- `SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL)` on capture/encode thread + both audio threads.

**WGC Stale-HMONITOR Fix (capture.rs):**
- `new_excluding()` outer retry re-resolves HMONITOR on each attempt — fixes E_INVALIDARG after VDD devnode topology cycle at boot.

**Crash-to-exit Hardening (lib.rs / nova-server.rs):**
- WGC and NVENC init failures now propagate via `?` instead of `.expect()` panic — `run()` returns `Err`, main exits with code 1.

### Phase 11 candidates:
- HDR10 colour verification on Android Moonlight (HEVC Main10 + TV)
- AV1 end-to-end test (advertised in `ServerCodecModeSupport`, shim implemented, not yet confirmed live)
- Xbox HEVC: currently reports `x-nv-clientSupportHevc:0` in v1.18.0 — investigate
- `audio.endpoint_override` in `nova.toml` wired into WASAPI pipeline (`audio.rs`)
- Monitor rename visible in Display Settings via monitor child-devnode (`CM_Set_DevNode_Property`)

See `memory/project_nova_state.md` for full session history.
