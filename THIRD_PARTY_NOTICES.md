# Third-Party Notices

Nova and Echo are licensed under your choice of the [MIT License](LICENSE-MIT) or
the [Apache License 2.0](LICENSE-APACHE). Copyright (c) 2026 Bobby "Zero" Spicer.

They are built on, ship with, or work alongside the software listed below. Each
component remains under its own licence, and the full licence texts are in the
[`licenses/`](licenses/) folder. The Nova installer copies this file, both Nova
licence files and the licence texts of the components it ships into the install
directory.

---

## Included in the Nova host installer

### Virtual Display Driver (MttVDD)
- **What it does:** the virtual monitor Nova streams from (headless 4K/120 Hz, HDR).
- **Authors:** MikeTheTech and the Virtual Display Driver contributors,
  <https://github.com/VirtualDrivers/Virtual-Display-Driver>
- **Version:** the `MttVDD` driver files (`.inf`, `.cat`, `.dll`) from the
  VDD.Control 25.7.23 package, redistributed unmodified. Nova installs the
  driver itself through Windows' SetupAPI; the package's other tools are not
  shipped.
- **Licence:** MIT, Copyright (c) 2024 Virtual Display, [`licenses/Virtual-Display-Driver-MIT.txt`](licenses/Virtual-Display-Driver-MIT.txt)

Thank you to MikeTheTech and the Virtual Display Driver contributors. Nova's
headless streaming would not exist without their driver.

### ViGEmBus
- **What it does:** the virtual Xbox 360 controller bus that gamepad input is
  injected through.
- **Author:** Nefarius Software Solutions e.U., <https://github.com/nefarius/ViGEmBus>
- **Version:** the official signed installer `ViGEmBus_1.22.0_x64_x86_arm64.exe`
  (v1.22.0, SHA-256 `89220a7865076b342892f98865f3499fb7c4cfd673159e89d352c360fd014c6a`),
  redistributed unmodified. The Nova installer runs it silently only when the
  driver is not already installed, and does not keep a copy afterwards.
- **Licence:** BSD 3-Clause, Copyright (c) 2016-2020 Nefarius Software Solutions e.U., [`licenses/ViGEmBus-BSD-3-Clause.txt`](licenses/ViGEmBus-BSD-3-Clause.txt)

### NVIDIA Video Codec SDK (headers and `NvEncoder` sample classes)
- **Author:** NVIDIA Corporation
- Compiled into `nova_shim.dll`. The `NvEncoder` classes are modified (for
  example, the IVF container wrapping is disabled for AV1).
- **Licence:** MIT, Copyright (c) 2010-2024 NVIDIA Corporation, [`licenses/NVIDIA-Video-Codec-SDK-MIT.txt`](licenses/NVIDIA-Video-Codec-SDK-MIT.txt)
- Encoding needs an NVIDIA GPU and driver, which are not part of Nova.

### AMD Advanced Media Framework (AMF) headers
- **Author:** Advanced Micro Devices, Inc., <https://github.com/GPUOpen-LibrariesAndSDKs/AMF>
- **Version:** the public headers (`amf/public/include`, core and encoder
  components) from AMF v1.5.3, commit `57ee0cf`, unmodified, in
  `nova-server/shim/third_party/amf`. They are compiled into `nova_shim.dll`.
  None of the AMF SDK's samples or libraries are included, so the FFmpeg
  sentence in AMD's licence file does not apply to Nova.
- **Licence:** MIT, Copyright (c) 2016 Advanced Micro Devices, Inc., [`licenses/AMD-AMF-MIT.txt`](licenses/AMD-AMF-MIT.txt)
- Encoding on AMD needs an AMD GPU and its display driver (`amfrt64.dll`),
  which are not part of Nova. AMD's notice that it grants no licence to codec
  standards applies here as it does to every encoder.

### Intel Video Processing Library (libvpl) dispatcher and API headers
- **Author:** Intel Corporation, <https://github.com/intel/libvpl>
- **Version:** libvpl 2.17.0, commit `ec718e8`: the API headers and the
  dispatcher sources, unmodified, in `nova-server/shim/third_party/libvpl`.
  The dispatcher is compiled from source into `nova_shim.dll`.
- **Licence:** MIT, Copyright (c) 2020 Intel Corporation, [`licenses/Intel-libvpl-MIT.txt`](licenses/Intel-libvpl-MIT.txt)
- Encoding on Intel needs an Intel GPU and its display driver (the oneVPL GPU
  runtime), which are not part of Nova.

### Rust crates
`nova-server.exe` and `nova-relay.exe` are built from about 220 open-source Rust
crates, almost all under MIT and/or Apache-2.0, plus a few under BSD, ISC,
Unicode-3.0, Zlib and MPL-2.0. Every crate, its copyright holders and its licence
text are listed in [`licenses/RUST_CRATES_HOST.md`](licenses/RUST_CRATES_HOST.md),
which `licenses/generate-rust-notices.py` generates from `Cargo.lock`.

The one MPL-2.0 crate, `attohttpc`, is used unmodified. Its source is available
at <https://github.com/sbstp/attohttpc>.

---

## Included in Echo for Xbox

### FFmpeg (libavcodec, libavutil, libswresample)
- **Authors:** the FFmpeg developers, <https://ffmpeg.org>
- **Version:** `n7.1`, source <https://git.ffmpeg.org/ffmpeg.git> (tag `n7.1`)
- **Licence:** GNU Lesser General Public License v2.1 or later, [`licenses/FFmpeg-LGPL-2.1.txt`](licenses/FFmpeg-LGPL-2.1.txt)
- Shipped as separate, dynamically linked DLLs (`avcodec-61.dll`,
  `avutil-59.dll`, `swresample-5.dll`), unmodified. It is configured with
  **no** `--enable-gpl` and **no** `--enable-nonfree`, so only LGPL code is
  included. The exact configuration and build steps are in
  [`xbox/build-ffmpeg.ps1`](xbox/build-ffmpeg.ps1), which rebuilds these DLLs
  from the source above.

### Opus (libopus)
- **Authors:** Xiph.Org Foundation and the Opus contributors, <https://opus-codec.org>
- **Version:** `v1.5.2`, statically linked (microphone encoding)
- **Licence:** BSD 3-Clause, [`licenses/Opus-BSD-3-Clause.txt`](licenses/Opus-BSD-3-Clause.txt)

### C++/WinRT
- **Author:** Microsoft Corporation
- **Licence:** MIT, [`licenses/CppWinRT-MIT.txt`](licenses/CppWinRT-MIT.txt)

### Rust crates
`echo_xbox.dll` is built from the Rust crates listed in
[`licenses/RUST_CRATES_ECHO.md`](licenses/RUST_CRATES_ECHO.md).

---

## Included in Echo for Android

### AndroidX and Jetpack Compose
- **Author:** The Android Open Source Project / Google LLC
- **Licence:** Apache License 2.0, [`LICENSE-APACHE`](LICENSE-APACHE)
- Components: Activity Compose, Compose UI / Foundation / Animation / Material 3 /
  Material Icons, Core KTX, Lifecycle Runtime KTX.

### Rust crates
The Echo native library is built from the Rust crates listed in
[`licenses/RUST_CRATES_ECHO.md`](licenses/RUST_CRATES_ECHO.md).

---

## Supported, but not included

Nova works with the following software and can use it when it is installed.
**Nova does not include, distribute, sell or license any of it.** Each is
obtained from its own publisher and is used under that publisher's terms,
including any licence fee. Nova is not affiliated with or endorsed by any of
these publishers.

| Software | Publisher | What Nova uses it for |
|---|---|---|
| [VirtualHere](https://www.virtualhere.com/) USB Server and USB Client | VirtualHere | USB devices over the network, alongside a stream. Nova 2.0 plans per-session integration; VirtualHere will still have to be obtained and licensed from VirtualHere. |
| [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) | VB-Audio Software (donationware) | The PC-side endpoint for Echo's microphone passthrough. **Required for the microphone: without it, microphone passthrough does not work.** See below. |
| Steam Streaming Speakers | Valve Corporation (installed with Steam) | Silent "ghost" audio output so game audio plays on the client only |
| NVIDIA Virtual Audio | NVIDIA Corporation (installed with the NVIDIA driver) | Alternative ghost audio output |
| [Moonlight](https://moonlight-stream.org/) | The Moonlight project (GPL-3.0) | A client Nova streams to. Nova implements the GameStream protocol independently and contains no Moonlight code. |

### VB-CABLE (VB-Audio Virtual Cable)

The origin of VB-CABLE : www.vb-cable.com

VB-CABLE is a donationware, all participations are welcome.

VB-CABLE is written and owned by Vincent Burel / VB-Audio Software
(<https://vb-audio.com/Cable/>), licensed under VB-Audio's terms
(<https://vb-audio.com/Services/licensing.htm>). Nova's microphone passthrough
plays the client's microphone into it, so **if VB-CABLE is not installed,
microphone passthrough does not work.**

Nova does not include VB-CABLE. When the user agrees, the Nova installer (or
Nova itself, the first time a client turns its microphone on) downloads
VB-Audio's unmodified driver package from VB-Audio's own server
(`download.vb-audio.com`), checks it against a pinned SHA-256 and VB-Audio's
code signature, and runs VB-Audio's own setup program, which the user clicks
through. Nova uninstalls nothing of VB-CABLE; remove it with VB-Audio's setup.
Corporate or professional deployments must license VB-CABLE from VB-Audio.

---

## Acknowledgements

These open-source projects were studied as references while building Nova. No
code from them is included in Nova.

- **[Sunshine](https://github.com/LizardByte/Sunshine)** (LizardByte) and
  **[Apollo](https://github.com/ClassicOldSong/Apollo)**: Windows streaming-host
  techniques such as desktop switching, secure-desktop capture and the NVENC
  configuration.
- **[moonlight-common-c](https://github.com/moonlight-stream/moonlight-common-c)**:
  the client side of the GameStream protocol, used to check Nova's wire behaviour.

---

## Trademarks

NVIDIA, GeForce, GeForce Experience, GameStream and NVENC are trademarks of
NVIDIA Corporation. AMD, Radeon and Ryzen are trademarks of Advanced Micro
Devices, Inc. Intel, Arc and Quick Sync are trademarks of Intel Corporation.
Microsoft, Windows, Xbox and Microsoft Store are trademarks
of the Microsoft group of companies. Android is a trademark of Google LLC.
Steam is a trademark of Valve Corporation. All other trademarks are the property
of their respective owners. They are used here only to describe compatibility.
Nova and Echo are independent projects, not affiliated with or endorsed by any
of these companies.
