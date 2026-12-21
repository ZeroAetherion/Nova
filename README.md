<div align="center">

# Nova & Echo

**Stream your PC to an Xbox, a phone or any Moonlight client: 4K120 HDR10, from the couch or from anywhere.**

[![Latest release](https://img.shields.io/github/v/release/ZeroAetherion/Nova?label=release&color=2ea44f)](https://github.com/ZeroAetherion/Nova/releases/latest)
[![CI](https://github.com/ZeroAetherion/Nova/actions/workflows/release.yml/badge.svg?branch=main)](https://github.com/ZeroAetherion/Nova/actions/workflows/release.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)
<br>
[![Windows](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?logo=windows&logoColor=white)](https://github.com/ZeroAetherion/Nova/releases/latest)
[![Linux](https://img.shields.io/badge/Linux-preview-FCC624?logo=linux&logoColor=black)](https://github.com/ZeroAetherion/Nova/releases/tag/linux-preview-1)
[![Xbox](https://img.shields.io/badge/Xbox-Microsoft%20Store-107C10?logo=xbox&logoColor=white)](https://apps.microsoft.com/detail/9NBGGQF3D377)
[![Android](https://img.shields.io/badge/Android-8.0%2B-3DDC84?logo=android&logoColor=white)](https://github.com/ZeroAetherion/Nova/releases/latest)

[Download](#download--quick-start) · [Features](#features) · [Troubleshooting](#troubleshooting) · [How it works](#architecture) · [Contributing](CONTRIBUTING.md)

</div>

**Nova** is a game-streaming host for your PC, written in Rust and C++. It speaks the GameStream protocol, so every [Moonlight](https://moonlight-stream.org) client works with it unchanged, and it encodes on NVIDIA, AMD and Intel GPUs. **Echo** is Nova's own client, for Xbox and Android. It reaches your PC over the internet without port forwarding, and adds two-way audio, controller rumble and Wake-on-LAN.

---

## Download & Quick Start

| You want to… | Get | Where |
|---|---|---|
| **Host** on a Windows 10/11 PC | `Nova_Setup_<version>.exe` | [Latest release](https://github.com/ZeroAetherion/Nova/releases/latest) |
| **Play** on Xbox Series X\|S | **Echo Stream Client** | [Microsoft Store](https://apps.microsoft.com/detail/9NBGGQF3D377) |
| **Play** on Android 8.0+ | `echo-android-v<version>.apk` | [Latest release](https://github.com/ZeroAetherion/Nova/releases/latest) (sideload) |
| **Play** on anything else | Moonlight | [moonlight-stream.org](https://moonlight-stream.org) |
| **Host** on Linux | `nova-linux-test.tar.gz` | [Linux Preview](https://github.com/ZeroAetherion/Nova/releases/tag/linux-preview-1) (see [Linux](#linux-preview)) |

1. **Install Nova on the PC.** Run `Nova_Setup_<version>.exe` (it needs administrator rights). It sets up the Nova service, the virtual display, the virtual controller driver and the firewall rules, and offers to install **VB-CABLE** for the microphone (see below); nothing else needs installing first. The files are not code-signed yet, so Windows SmartScreen warns about an unknown publisher: check the file against `SHA256SUMS.txt` from the release, then choose **More info → Run anyway**.
2. **Install a client** from the table above.
3. **Pair.** Pick your PC in the client (it appears by itself on the same network). The client shows a PIN; type it into the dialog Nova opens on the PC.
4. **Stream.** Choose **Virtual Desktop** to stream onto a monitor of its own, at the client's resolution, while the PC's own screens are left alone. Choose **Desktop** to mirror your main monitor.

Optional extras: install [Steam](https://store.steampowered.com) on the PC so its **Steam Streaming Speakers** keep the PC's own speakers quiet while you stream; [VB-CABLE](https://vb-audio.com/Cable/) by VB-Audio Software lets your phone or Xbox headset be the PC's microphone (**without it, microphone passthrough does not work**; setup and Nova both offer to install it); enable **UPnP** on your router so Echo works from cellular (pair on Wi-Fi once first).

Free code signing provided by [SignPath.io](https://signpath.io), using a certificate by [SignPath Foundation](https://signpath.org).
See the [code signing policy](#code-signing-policy).

---

## Features

| | |
|---|---|
| 🎞️ **Picture** | Up to **4K 120 Hz HEVC Main10 / HDR10**, validated to ~84 Mbps continuous. H.264 and HEVC everywhere; AV1 when your GPU can encode it. |
| 🖥️ **Any GPU** | NVIDIA (NVENC), AMD (AMF) and Intel (Quick Sync), chosen automatically. |
| 🪟 **A monitor of its own** | Each stream gets a headless virtual display at the client's resolution and refresh rate. No dummy plug, and your physical monitors come back exactly as they were. |
| 🔒 **Lock-screen streaming** | Reboot the PC, connect, and type your Windows PIN with the remote keyboard. UAC prompts stream too. |
| 🌍 **From anywhere** | Echo hole-punches through NAT, with UPnP set up for you. Your video goes straight between your devices, never through a third-party server. |
| ⏸️ **Sessions that wait** | Drop the connection and your desktop is held for ten minutes. Echo hands a live stream between Wi-Fi and cellular without ending it. |
| 🎮 **Controllers** | Virtual Xbox controllers with rumble, plus a controller mouse mode (Start + Select). |
| 🔊 **Audio both ways** | Game audio to the client, and the client's microphone into the PC. |
| ⏰ **Wake-on-LAN** | Wake a sleeping PC from Echo or Moonlight. |
| 🛡️ **Private** | No telemetry, no accounts. See [PRIVACY.md](PRIVACY.md). |

| Platform | App | Role | Status |
|---|---|---|---|
| Windows 10 / 11 (x64) | Nova | host | ✅ Stable |
| Linux (glibc 2.39+, e.g. Ubuntu 24.04) | Nova | host | 🧪 Preview |
| Xbox Series X\|S | Echo Stream Client | client | ✅ [Microsoft Store](https://apps.microsoft.com/detail/9NBGGQF3D377) |
| Android 8.0+ (64-bit ARM) | Echo | client | ✅ APK on [Releases](https://github.com/ZeroAetherion/Nova/releases/latest) |
| Android, iOS, Windows, macOS, Linux, TVs, … | Moonlight | client | ✅ Works unmodified |

<details>
<summary><b>Full status of every layer</b></summary>

| Layer | Status |
|---|---|
| Pairing (RSA/AES-ECB, PEM plaincert) | ✅ Xbox & Android confirmed |
| Per-client trust — TLS client-cert identity, per-device store | ✅ Working |
| Pairing PIN dialog across the process split (Master↔Worker relay) | ✅ Working |
| RTSP handshake (OPTIONS/DESCRIBE/SETUP×3/ANNOUNCE/PLAY) | ✅ Working |
| H.264 video (NVENC CBR, infinite GOP, intra-refresh) | ✅ Working |
| HEVC Main8 / Main10 | ✅ Shipped — 4K@120, validated to ~84 Mbps continuous |
| AV1 Main8 (SDR, low-overhead OBU) | ✅ Working (Pixel 9 Pro confirmed); offered only when the encoding GPU has an AV1 encoder |
| Encoders: NVIDIA NVENC, AMD AMF, Intel Quick Sync (oneVPL), automatic GPU choice | ✅ Shipped in Beta 3 |
| HDR10 (HEVC Main10, BT.2020 PQ, MDCV/CLL SEI, configurable SDR white level) | ✅ Shipped — Xbox (4K120) and Android |
| 120 Hz negotiation (CCD-committed refresh) | ✅ Working |
| Strict frame pacing (duplicate P-frames on a static desktop) | ✅ Working |
| RTP packetizer + Reed-Solomon FEC | ✅ Working |
| ENet control stream (IDR, ping, input, disconnect) | ✅ Working |
| Congestion control (loss-driven bitrate cut + ramp-back) | ✅ Working |
| Audio (WASAPI loopback → Opus → RTP, AES-128-CBC) | ✅ Working |
| Ghost audio sink + mid-session routing watchdog (follows an output you pick) | ✅ Working |
| Mouse (absolute + raw relative), keyboard, gamepad (ViGEmBus) | ✅ Working |
| **Controller rumble / force feedback** → Moonlight (`0x010b`) and Echo | ✅ Shipped |
| Duplicate input filtering: a controller button never also arrives as a keyboard key | ✅ Shipped (host-side, every client) |
| Cursor compositing (WGC native; manual blend on DDA incl. HDR) | ✅ Working |
| Universal Virtual Display Driver (all apps, headless) | ✅ Working |
| VDD boots dormant — physical monitors undisturbed | ✅ Working |
| Dynamic resolution (VDD follows client negotiation, IddCx/CCD-native) | ✅ Working |
| Dynamic monitor naming (renames VDD to client device) | ✅ Working |
| `/resume` after client quit-without-disconnect (zombie sessions) | ✅ Working |
| **Master/Worker split — network survives sign-out & session swap** | ✅ Working |
| Secure-desktop capture (UAC / Ctrl+Alt+Del / lock screen mid-stream) | ✅ Working (WGC↔DDA live swap) |
| **Lock-screen streaming — connect pre-login, see the PIN screen** | ✅ Working |
| **Remote PIN entry — SYSTEM input helper defeats the UIPI swallow** | ✅ Working |
| SYSTEM launcher service (`NovaService`) — no logon task needed | ✅ Working |
| **Detached sessions — a client that vanishes keeps its display for 10 min** | ✅ Working |
| Per-session bitrate budget (resolution/fps ceiling, audio reserve) | ✅ Working |
| Physical display-mode baseline — the monitor comes back as it was | ✅ Working |
| Emergency display restore (logoff/shutdown/crash paths) | ✅ Working |
| **Wake-on-LAN**: real NIC MAC published in both mDNS records and `/serverinfo`, NIC armed at start | ✅ Shipped |
| Monitor wake state: the VDD is never enabled on the sign-in screen, so the physical monitor wakes lit after boot | ✅ Shipped |
| Local stream recording (tray → Start Recording, MKV by remux, no re-encode) | ✅ Working |
| Tray bug reporter (zips logs + specs, opens a prefilled GitHub issue, uploads nothing) | ✅ Working |
| `nova.toml` runtime config (no recompile needed) | ✅ Working |
| Self-contained Inno Setup installer (static CRT, firewall rules, bundled ViGEmBus, start check) | ✅ Working |

</details>

---

## Troubleshooting

> [!TIP]
> **Something not right?** Right-click Nova's icon in the system tray and choose **Report an Issue…**. Nova saves a zip of its logs and this PC's details to your Desktop and opens a prefilled GitHub issue; attach the zip, describe what you saw, and submit. Nothing is uploaded without you. On Linux, attach `~/.config/nova/nova.log` (`nova-server log-path` prints where it is).

| Symptom | Try this |
|---|---|
| The client doesn't find the PC | Make sure both are on the same network. Some Wi-Fi access points block multicast: add the PC's IP address by hand in the client. |
| The PC's speakers keep playing during a stream | Nova mutes them for the stream when there is no Steam Streaming Speakers device (it unmutes them afterwards); a few sound cards can only mute in software, which would silence the stream too, so Nova leaves those playing. Installing Steam on the PC adds Steam Streaming Speakers, which works on every PC. |
| Echo can't connect over cellular | Enable UPnP on your router, and pair once on Wi-Fi before leaving. Without UPnP, forward TCP 8443 and UDP 47998 to the PC yourself. If Nova's log reports carrier-grade NAT, your ISP's network can't be reached from outside at all. See [Streaming from anywhere](#streaming-from-anywhere--zero-config-wan). |
| Android won't install the APK over an older Echo | Builds before 0.1.1 were signed with a different key. Uninstall the old Echo, install the new one and pair again. |
| 4K 120 Hz stutters or won't start in H.264 | Choose HEVC or AV1 in the client: H.264 tops out below 4K120 on many decoders. |
| You found a security problem | Please report it privately; see [SECURITY.md](SECURITY.md). |

Questions and ideas are welcome in [Discussions](https://github.com/ZeroAetherion/Nova/discussions).

---

## Echo — Nova's own client

Nova serves **Moonlight** clients unchanged. Echo is a
second, parallel path: Nova's own native client, built so the host can be
reached over the internet without port forwarding and so features Moonlight's
protocol has no room for can exist at all.

Echo runs over **one hole-punched UDP path**, with every datagram sealed under
per-session AES-128-GCM keys exchanged over TLS. It shares Nova's capture,
encoder and audio pipeline wholesale — Echo added framing, not media.

**Echo for Xbox is published as _Echo Stream Client_ on the Microsoft Store**
(Store ID [`9NBGGQF3D377`](https://apps.microsoft.com/detail/9NBGGQF3D377)).
It is a native UWP app: FFmpeg driving D3D11VA for 4K120 hardware decode, HDR10
engaged only while a stream runs, XAudio2 for game audio. Echo for Android is
built from `android/`. Moonlight clients keep working unchanged beside both.

| Capability | Status |
|---|---|
| NAT hole punching + relay signalling (no port forwarding) | ✅ Working |
| Per-session sealed media (AES-128-GCM, FEC over ciphertext) | ✅ Working |
| Android client — HEVC via MediaCodec onto a SurfaceView | ✅ Working |
| **Xbox client (UWP) — 4K120 HEVC Main10 / HDR10, game audio — on the Microsoft Store** | ✅ Shipped |
| GameStream PIN pairing from the client, RSA-2048 identity | ✅ Working |
| Mouse (relative + absolute) and keyboard, own unreliable channel | ✅ Working |
| **Microphone passthrough — the phone becomes the PC's mic** | ✅ Working |
| **Game audio downstream — host → client, Opus, jitter-buffered** | ✅ Working |
| **A/V sync engine — video delayed to meet audio's hardware floor** | ✅ Working |
| **Zero-config discovery — the phone finds the PC by itself (`_echo._tcp`)** | ✅ Working |
| Reconnect into a detached session — display and desktop still there | ✅ Working |
| Survives backgrounding, screen lock and Activity teardown | ✅ Working |
| LAN-direct path (skip the relay on the same subnet) | ✅ Working |
| Gamepad over Echo (physical controllers → ViGEmBus), **rumble back to the pad** — Xbox + Android | ✅ Shipped |
| Keyframeless loss repair (RFI → long-term reference → IDR, client acks) | ✅ Working |
| **Xbox microphone — Opus, controller headset, auto-reconnects after a pad power cycle; mic volume slider in the Menu + View overlay** (0.1.4.0+) | ✅ Shipped |
| Android HDR10 | ✅ Shipped |
| Xbox stream quality presets (4K/1440p/1080p/720p × 60/120) + bitrate slider (4K120 → 84 Mbps) | ✅ Shipped |
| **Wake-on-LAN** — wake a sleeping host from its offline card (Xbox + Android) | ✅ Shipped |
| Console stays awake for the whole stream, even when input arrives only via VirtualHere | ✅ Shipped |
| Duplicate input filtering — Xbox pad presses are no longer also sent as keyboard keys (0.1.5.0+) | ✅ Shipped |
| Seamless Wi-Fi ↔ cellular handover mid-stream | ✅ Working |

### Audio, both directions

Upstream (**phone mic → PC**) renders into VB-CABLE and appears in Windows as
"CABLE Output" — any application can select it. Downstream (**PC → phone**)
carries the same Opus the GameStream path encodes, sealed onto Echo's own
channel because an Echo client listens on nothing but its punched path.

The two are kept apart by construction: the microphone renders into VB-CABLE,
and the game-audio ghost sink resolver refuses to select it. Pointing both at
one cable would feed the game back to the remote user as their own microphone.

**Microphone setup — VB-CABLE (required for the microphone).** Microphone
passthrough is built on [VB-Audio Virtual Cable](https://vb-audio.com/Cable/)
by VB-Audio Software. **If VB-CABLE is not installed, microphone passthrough
does not work**; everything else streams normally.

- **The Nova installer** offers it as a ticked option ("Install VB-CABLE by
  VB-Audio Software") whenever it is missing. Nova does not ship VB-CABLE: the
  installer downloads VB-Audio's own package from vb-audio.com, checks it
  against a pinned checksum and VB-Audio's code signature, and opens
  VB-Audio's own setup window. Click **Install Driver** there.
- **If you skipped it**, Nova asks on the PC the first time a client turns its
  microphone on, and installs it the same way. The microphone starts working
  a few seconds after VB-CABLE is installed, without restarting Nova.
- **By hand:** download it from [vb-audio.com/Cable](https://vb-audio.com/Cable/),
  unzip it, and run `VBCABLE_Setup_x64.exe` as administrator.

Installing VB-CABLE can make Windows switch your default speakers or
microphone to the cable; Nova's installer puts them back. Echo's microphone
then appears in Windows as **"CABLE Output"**, ready for games, Discord and
anything else that takes a microphone. Leave the game-audio side alone: Nova
sends game audio through Steam Streaming Speakers (or NVIDIA Virtual Audio) on
purpose, for the reason above.

The origin of VB-CABLE : www.vb-cable.com. VB-CABLE is a donationware, all
participations are welcome: if you use it, please consider
[supporting VB-Audio](https://vb-audio.com/Cable/). Licensing:
[vb-audio.com/Services/licensing.htm](https://vb-audio.com/Services/licensing.htm).

On the Xbox the headset plugs into the controller and the audio travels as
Opus. The microphone level (0 = off, 50 = as captured, 100 = +6 dB) is on the
Settings screen and, since 0.1.4.0, on the in-stream overlay (hold
Menu + View). The microphone reconnects on its own if the controller is
switched off and back on mid-stream.

### USB peripherals over the network — VirtualHere

Nova and Echo work well alongside [VirtualHere](https://www.virtualhere.com/),
which shares USB devices over the network. Use it to pass a keyboard, mouse,
wheel, flight stick or wireless dongle from the couch straight to the PC while
the stream runs; the devices appear to Windows as if they were plugged in
locally, independent of Echo's own input channel. Echo keeps the console
awake for the whole stream, so a session driven entirely by VirtualHere
devices with the Xbox pad left untouched does not dim.

- [VirtualHere USB Server](https://www.virtualhere.com/usb_server_software): runs on the machine the devices plug into
- [VirtualHere USB Client](https://www.virtualhere.com/usb_client_software): runs on the Nova host

VirtualHere is third-party software with its own licence. Today it sits beside
Nova and is not integrated. Native per-session integration is part of
[Nova 2.0 Beta](#nova-20-beta--upcoming).

### Waking the host

Nova publishes its LAN adapter's real MAC address in both mDNS records
(`_echo._tcp` and `_nvstream`) and in `/serverinfo`, and arms the NIC for magic
packets at every start (`⏰ Wake-on-LAN:` in `nova-service.log`). Echo saves the
MAC with the host card, so a sleeping PC shows as an **offline card**, and
selecting it sends the magic packet. Moonlight's own Wake-on-LAN works too: it
used to receive a placeholder MAC. Nova does not change your BIOS WoL setting
or Fast Startup, but it reports both.

When the PC boots, the virtual display stays off until someone signs in. A
headless layout left over from an interrupted stream therefore cannot leave the
physical monitor dark on the sign-in screen.

### A/V sync

Audio latency on the reference device measures **190 ms** — 40 ms track buffer,
20 ms decoder, ~70 ms device output stage, plus 60–80 ms of jitter buffer. Most
of that is a hardware floor: the fast mixer path is already granted and the
jitter depth is burst insurance that measurement showed was necessary.

Audio cannot be pulled forward, so **video is pushed back** to meet it. The
client holds each frame a measured interval past its arrival, tracking the audio
pipeline's own latency reading automatically.

**It is off by default**, because it buys sync with input latency — a delayed
frame is a delayed view of your own mouse. Right for watching something, wrong
for playing something. The toggle lives in the stream's control panel and says
so.

### Finding the host

The phone discovers the PC by itself. Nova advertises `_echo._tcp` over mDNS —
a **second** service record, never extra keys on the `_nvstream` one Moonlight
reads — carrying the host's name, its certificate fingerprint, and the relay URL
and pin when both are configured. Tapping a result fills the connection form in.

The fingerprint in that record is **a hint that pre-fills a field, and nothing
more**. mDNS is unauthenticated: anything on the LAN can advertise a service and
claim any fingerprint. Echo never adopts it as the host's identity — that is
written only by a completed PIN handshake — and uses it solely to label a
discovered host as one you have already paired with.

### Streaming from anywhere — zero-config WAN

Live-confirmed 2026-08-20: frames from the PC to a phone on Verizon 5G, with no
port forwarding configured by hand.

Echo picks its route per connection, in order, and stops at the first that works:

| Stage | Route | When it wins |
|---|---|---|
| 1 | **LAN direct** — candidate exchange over the host's TCP control port, then a UDP punch | phone and PC on the same network |
| 2 | **Relay + STUN hole punch** — candidates traded through the relay, media punched peer-to-peer | anywhere else, including cellular |
| 3 | **Direct WAN** — a manually configured endpoint, offered as an extra punch candidate | a host behind a port forward whose reflexive address is wrong |

Stage 2 is what makes remote streaming work, and the relay only ever carries
*signalling* — the two ends trade addresses through it and then send media
directly to each other. Your video never passes through a third-party server.

**Two things have to be true for stage 2 to work by itself:**

**1. UPnP must be enabled on your router.** At startup Nova asks the gateway for
its public address and for two port mappings — the relay's TCP port and the
media UDP port. Nothing else is opened; Echo's LAN control port is deliberately
never forwarded. The log says what happened:

```
🌐 UPnP: router found at 10.0.0.1:49153
🌐 UPnP: forwarded UDP 47998 + TCP 8443 to 10.0.0.205 — this host is reachable at <public IP>
```

`🌐 UPnP: no router answered` means UPnP is switched off on the gateway (it
often ships that way), or the router does not support it. Enable it in the
router's admin page and restart the service. Mappings carry a lease and are
renewed while Nova runs, so a Nova that stops running stops holding them open.

If your ISP puts you behind carrier-grade NAT, Nova detects it — an "external"
address in `100.64.0.0/10` cannot be forwarded to — and says so rather than
advertising an address nothing can reach.

**2. Pair on Wi-Fi first, then leave.** The public address reaches the app
through the mDNS record, and mDNS only works on the local network. So a phone
must see the host at least once on Wi-Fi to store the endpoint it will dial from
cellular later. In practice: pair at home, then it works from anywhere.

Changed your relay or public address? Open the app once on Wi-Fi to let the new
value propagate, or set it by hand with a long-press on the host card →
**Edit endpoints**.

**No UPnP, or you would rather forward the port yourself:** forward TCP 8443 and
UDP 47998 to the host, and set `advertise_url` (see
[Configuration](#configuration--novatoml)). Leave `url` on loopback — that is how
*Nova* reaches its own relay, and pointing it at your public address would make
the host depend on NAT hairpinning to talk to a relay on the same machine.

### Leaving and coming back

A client that goes quiet — backgrounded, screen locked, phone in a pocket, signal
lost — no longer ends its session. Encoding and transmission stop immediately, so
neither the GPU nor the uplink is spent on someone who is gone, while the virtual
display and everything running on it are **held** for ten minutes. Reconnecting
resumes into the same desktop rather than rebuilding it.

The wire distinction is *"said goodbye"* versus *"went quiet"*: a client that
deliberately stops sends `stop_session` first, and that still tears down in full.
Only a silent vanish detaches.

Details, and the bugs that shaped all of it, are in `HANDOFF_ECHO_AUDIO.md`,
`HANDOFF_ECHO_INPUT.md`, `HANDOFF_ECHO_P2P.md` and `HANDOFF_ECHO_ANDROID.md`.

---

## Architecture

Nova runs as **three cooperating processes**, each holding exactly the privileges its job requires. This is not incidental complexity — Windows makes it mandatory, and each boundary below exists because a single-process design provably cannot cross it:

- **WGC capture needs an interactive user.** `Windows.Graphics.Capture`'s broker fails with `0x80070424` under SYSTEM, so the capture/encode process must run as the logged-in user.
- **The Winlogon desktop admits only SYSTEM.** Capturing the lock/PIN screen needs a SYSTEM-derived token, which the user-session process cannot obtain for itself.
- **Injecting input into the credential provider needs a SYSTEM *primary* token.** UIPI judges the injecting process's primary token, not a thread's impersonation token — see [the UIPI trap](#the-uipi-silent-swallow).
- **Session 0 cannot inject input at all.** `SendInput` is session-local, so the service can never do it on the Worker's behalf.

```
Moonlight client
      │  HTTP  :47989 / HTTPS :47984  (pairing + app list, client-cert verified)
      │  RTSP  :48010                 (session negotiation)
      │  ENet  :47999 UDP             (control — IDR, ping, input)
      │  RTP   :47998 UDP             (video frames + FEC)
      │  RTP   :48000 UDP             (Opus audio)
      ▼
┌──────────────────────────────────────────────────────────────────────┐
│  MASTER — `nova-server --service`   (NovaService, SYSTEM, Session 0) │
│  Owns ALL networking, so client connections survive sign-out,        │
│  fast user switching, and Worker respawns.                           │
│    pairing.rs · rtsp.rs · control.rs · rtp.rs · session_negotiate.rs │
│    mDNS · RtpSender · audio TX · Worker supervision                  │
└───────────────┬──────────────────────────────────┬───────────────────┘
                │ \\.\pipe\NovaControl             │ \\.\pipe\NovaInput
                │ \\.\pipe\NovaMedia               │ (only while locked)
                ▼                                  ▼
┌───────────────────────────────────┐  ┌────────────────────────────────┐
│  WORKER — `--worker`              │  │  INPUT HELPER                  │
│  (elevated USER, console session) │  │  `--system-input-helper`       │
│                                   │  │  (SYSTEM primary token,        │
│  capture/  wgc.rs · dda.rs ·      │  │   console session)             │
│            desktop_switch.rs      │  │                                │
│  encoder.rs → shim → NVENC        │  │  Spawned only for a secure-    │
│  virtual_display.rs (VDD/CCD)     │  │  desktop interlude; injects    │
│  audio.rs (WASAPI → Opus)         │  │  mouse/keyboard into Winlogon, │
│  input.rs (mouse/kbd/gamepad)     │  │  then is killed on unlock.     │
│  tray.rs (icon + PIN dialog)      │  │  Gamepad stays on the Worker.  │
└───────────────────────────────────┘  └────────────────────────────────┘
      │
   Root\MttVDD   (Virtual Display Driver — IddCx, MttVDD 25.7.23)
   Boots dormant (devnode disabled). Activated per-stream.
```

**Why the split matters.** Before Phase 16, signing out killed the one process that owned both the network and the capture pipeline, so every client connection died with it. Now the Master holds the sockets and the client session while Workers come and go underneath it — at sign-out, session swap, or a crash. The Master replays the active session's `ConfigureStart` to each newly-connected Worker so streaming resumes without the client noticing.

**Capture backends.** WGC is primary (HDR-capable, DWM-composited cursor). When the input desktop switches to the secure desktop — a UAC prompt, Ctrl+Alt+Del, or the logon/lock screen — Nova swaps live to DXGI Desktop Duplication on a dedicated thread that impersonates the service-supplied SYSTEM token, then swaps back when the interactive desktop returns. A Worker started before login boots directly on DDA, and if no backend is available yet it retries in place every 3 s instead of exiting (which would crash-loop against the service's respawn backoff).

**Frame pacing.** WGC/DDA only deliver frames on desktop damage, so a motionless screen used to starve the client's decoder and let CBR degrade the picture until something moved. Nova now re-submits the last captured surface as a duplicate P-frame on every missed slot, giving Moonlight an uninterrupted constant-fps bitstream — the idle bitrate goes into refining the static image instead. NVENC still idles at 0% when no client is connected.

### The UIPI "silent swallow"

Worth documenting because it costs days to diagnose. With SYSTEM impersonation and a successful `SetThreadDesktop(Winlogon)`, the Worker's `SendInput` calls **return success** at the PIN screen and nothing appears in the password field.

The ACL checks impersonation satisfies (`OpenInputDesktop`, `SetThreadDesktop`, DXGI duplication) are kernel-object checks, which honour a thread's impersonation token. Injected input reaching the credential provider is gated separately by UIPI/integrity in `win32k`, which evaluates the **injecting process's primary token** — and the Worker's is the interactive user (High integrity), below Winlogon's System integrity. The call is accepted at the API boundary and the event is dropped before the UI sees it, so there is no error to log. The signature of this trap: **capture works, input silently doesn't.**

Sunshine sidesteps it by running its host as SYSTEM-in-session, which Nova cannot do (WGC breaks). Nova instead spawns a minimal `--system-input-helper` process with a SYSTEM primary token into the console session for the duration of the interlude, and the Master detours mouse/keyboard packets to it. Everything else — WGC, HDR, audio, gamepad — stays with the interactive Worker.

---

## Media Pipeline

### SDR — H.264 / HEVC Main8 / AV1 Main8
WGC BGRA8 → typed-RTV pixel shaders (BT.709 full→limited) → NV12 → NVENC

### HDR10 — HEVC Main10
WGC R16G16B16A16_Float (FP16 scRGB, VDD Advanced Color) → pixel shaders (scRGB→P010 BT.2020 PQ) → NVENC HEVC Main10 + HDR10 MDCV/CLL SEI

### AV1 notes
Confirmed working end-to-end (Moonlight Android, Pixel 9 Pro). Nova emits the low-overhead OBU bitstream Moonlight expects (`TD → SEQ_HDR → FRAME` on keyframes) — the NVIDIA SDK sample class's default IVF container wrapping is disabled, which was the root cause of AV1 being undecodable in earlier builds. Currently 8-bit SDR (Main8, `0x1000`); AV1 Main10/HDR is a planned follow-up. **NVENC AV1 encode requires an RTX 40-series (Ada) or newer GPU.** Nova checks the encoding GPU at startup and advertises AV1 only when it passes (log line `🎞️ AV1 probe`); on any other GPU, clients negotiate HEVC or H.264 instead.

---

## Virtual Display Driver — Headless Mode

Nova manages the [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) (`Root\MttVDD`) lifecycle entirely in-process via SetupAPI + the Windows CCD API (`SetDisplayConfig`). No HDMI dummy plug needed.

**Boot sequence:**
1. Pre-seeds all supported modes (720p/1080p/1440p/4K × 30/60/120Hz) into `vdd_settings.xml`
2. Enables HDRPlus in `vdd_settings.xml` (required for Advanced Color / FP16 mode)
3. Cycles the devnode once so the driver loads the full mode table, heals any stale headless topology left by an unclean shutdown, then hardware-disables the devnode (`DICS_DISABLE`) — invisible to DXGI/CCD/PnP until a client connects
4. Sweeps phantom monitor devnodes left behind by previous enable/disable cycles

**On stream start:**
1. `DICS_ENABLE` wakes the devnode; a CCD guard prevents it stealing primary on arrival
2. `SetDisplayConfig(SDC_TOPOLOGY_EXTEND)` adds the VDD as a secondary display
3. CCD source-mode write snaps the VDD to the client-negotiated resolution **and refresh** (IddCx ignores legacy `ChangeDisplaySettingsExW`; the target-mode index is invalidated so 120 Hz actually commits, and the committed value is read back and logged)
4. CCD topology write makes the VDD primary and deactivates physical display paths (true headless)
5. `SPDRP_FRIENDLYNAME` renames the VDD devnode to the connected device's paired name (e.g. "Xbox")
6. WGC rebinds to the VDD; the encoder is recreated at the negotiated resolution
7. The Worker launches the selected app **onto the virtual display** (the VDD is primary by this point, so windows can't open on the sleeping physical panel)
8. On stream end: full CCD topology restore, audio endpoint restore, devnode disabled again

**App routing.** Apps 2 (Steam Big Picture), 3 (Xbox app), 4 (RetroArch), and 5 (Virtual Desktop) all run headless on the virtual display. App 1 (Desktop) mirrors the physical primary. `nova.toml → headless_for_all_apps = true` (the default) keeps apps 2–4 headless; `false` restricts headless mode to App 5. **App 1 always mirrors the physical display, whatever the setting** — `app_launcher::uses_virtual_display` returns before it reads the flag — so a client that wants its own monitor must ask for App 5.

**Display safety net:** `impl Drop`, console-ctrl hooks, and a dedicated `WM_ENDSESSION` monitor window all funnel into one claim-once emergency restore — physical monitors come back even on logoff, OS shutdown, or a hard crash mid-stream. Boot-time healing covers the power-loss case.

---

## Building from source

```bash
git clone https://github.com/ZeroAetherion/Nova.git
cd Nova
cargo build --release
.\target\release\nova-server.exe --install-service
```

The service deployment is strongly recommended — it is what enables lock-screen streaming, secure-desktop capture, and session survival. A bare `.\nova-server.exe` still runs the legacy single-process host for quick local testing.

On first run Nova creates `nova.toml` in the exe directory. Edit it to change bitrate, codec, fps, and other settings without recompiling.

**CLI overrides** (all optional — `nova.toml` values used when omitted):
```
--codec h264|hevc|av1    Encoder codec
--bitrate N              Bitrate Kbps
--fps N                  Frame rate
--fec N                  FEC parity % (0 = disabled)
--width N / --height N   VDD boot resolution
```

**Service / deployment subcommands:**
```
--install-service        Register NovaService (SYSTEM launcher, auto-start)
--uninstall-service      Stop + remove the service
--install / --uninstall  Legacy scheduled-task deployment (fallback — no
                         secure-desktop or lock-screen capture)
```

**Internal modes** (spawned by the service, not for manual use): `--worker`, `--system-input-helper`, `--service`, `--system-token <n>`, `--system-fallback`, `--skip-vdd-cycle`.

---

## Linux (preview)

The Linux host is the same protocol core as the Windows one (pairing, RTSP, control, RTP + FEC, QoS, Echo) running in **one process**, with Linux capture, encoding, input and audio underneath. **It has streamed on real hardware**: Ubuntu 24.04.5 LTS Desktop (GNOME), booted from a live USB on a Ryzen 7 9800X3D — first through its integrated Radeon GPU, then with Secure Boot off and NVIDIA's own driver installed for the RTX 5070.

| Piece | Linux backend | State |
|---|---|---|
| Video encoding | VA-API through `libnova_vaapi.so` (a minimal FFmpeg, loaded at run time) | ✅ **Confirmed on hardware**: AMD `radeonsi`, H.264 + HEVC |
| Video encoding, NVIDIA | NVENC through CUDA, compiled into `nova-server`; the NVIDIA driver's libraries are loaded at run time | ✅ **Streamed on hardware** (RTX 5070, Ubuntu 24.04 live USB with NVIDIA's driver); H.264, HEVC and AV1 with lost-frame repair by reference invalidation tested through WSL's GPU passthrough |
| Screen capture | `xdg-desktop-portal` ScreenCast + PipeWire, permission remembered after the first approval | ✅ **Confirmed on hardware**: ScreenCast portal v5 (GNOME) |
| Audio capture | PipeWire monitor of the default output → Opus | ✅ **Confirmed on hardware** |
| Host speakers muted while streaming | a PipeWire "ghost" null sink made the default output for the session, then the user's output put back | ✅ Tested against a live PipeWire + WirePlumber (CI runs it); ⚠️ not yet checked on a desktop |
| Keyboard + mouse | `/dev/uinput` virtual devices | ✅ **Confirmed on hardware** (needs the bundled udev rule) |
| Pairing | a PIN dialog that opens when a client pairs (zenity or kdialog), or `nova-server pin <PIN>` | ✅ `pin` **confirmed on hardware**; the dialog is new |
| Log file | `~/.config/nova/nova.log`, every line time-stamped, rotated at 16 MB; also copied to the terminal or the journal | ✅ Tested in CI (the end-to-end run checks it); ⚠️ new |
| Tray icon | a StatusNotifierItem with a dbusmenu menu: stream state, End Stream, Pair Device, View Log, Open Log Folder, Start Nova When I Sign In, Clear Paired Devices, Quit | ✅ Tested in CI against a stand-in tray host; ⚠️ not yet seen on a desktop. GNOME needs the AppIndicator extension (on by default in Ubuntu) |
| Start at sign-in | a `systemd --user` unit, bound to `graphical-session.target` | ✅ `systemd-analyze` accepts it (CI); ⚠️ new |
| Intel GPUs (`iHD`), KDE Plasma, AV1 | same backends | ⚠️ Built, not yet tested on hardware |
| Gamepads | virtual Xbox 360 pads through `/dev/uinput`, declared as the kernel's own `xpad` driver declares one (so SDL, Steam and Proton map them with no setup); rumble back to the client; controller mouse mode (Start+Select) as on Windows | ✅ Tested in CI against the real kernel: the pad reads back through evdev, udev tags it a joystick, rumble a game uploads reaches the client path; ⚠️ not yet played with |
| HDR, zero-copy capture into NVENC, DualSense | — | 🔜 Not started |

**Getting it.** The **Linux Preview** on the [Releases](https://github.com/ZeroAetherion/Nova/releases) page carries the bundle and its checksums; if something goes wrong, attach `~/.config/nova/nova.log` to an issue. Each CI run on GitHub Actions also uploads a `nova-linux-test` artifact containing `nova-linux-test.tar.gz`: `nova-server`, `libnova_vaapi.so`, `test-probe.sh`, a udev rule, click-to-run helpers, a README and checksums. It is built on Ubuntu 24.04 and needs glibc 2.39 or newer (Ubuntu 24.04 and its derivatives such as Linux Mint 22, Fedora 40, Debian 13, Arch) plus standard desktop libraries: `libpipewire-0.3`, `libopus`, `libva` + `libva-drm`, and a VA-API driver (`mesa-va-drivers` for AMD, `intel-media-va-driver` for Intel). NVENC needs NVIDIA's own driver (not nouveau), but no NVIDIA library is needed to start: the same binary runs on every GPU.

**Without a terminal:** extract the archive, right-click `nova-setup.sh` → *Run as a Program*. Nova Setup installs the missing VA-API packages (and zenity, for dialogs), the udev rule for remote input, installs Nova for your user in `~/.local/lib/nova`, adds **Nova Host**, **Nova Pair**, **Nova Log** and **Nova Probe** launchers (right-click any of them for *View Log* and *Open Log Folder*), offers to run Nova in the background at every sign-in, then runs the probe. Run it again from a newer bundle to update; `nova-uninstall.sh` undoes it (pairings and the log are kept). The same steps by hand:

```bash
tar xzf nova-linux-test.tar.gz && cd nova-linux-test   # in your home folder, not on a FAT/NTFS stick
./test-probe.sh            # PASS/FAIL per check; READY (0), PARTIAL = test pattern only (1), NOT READY (2)
./nova-server              # first start asks for screen-share permission on the desktop
./nova-server pin 1234     # in a second terminal, with the PIN the client shows
./nova-server log-path     # where nova.log is
./nova-server service install   # start at sign-in (a systemd user unit), and now
```

**On an Ubuntu 24.04 live USB** ("Try Ubuntu"), the image leaves out three packages a normal install usually has. `test-probe.sh` reports them; install them and run it again:

```bash
sudo apt update && sudo apt install libva2 libva-drm2 mesa-va-drivers
```

**Remote keyboard and mouse** need the bundled udev rule, once:

```bash
sudo cp 60-nova-uinput.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo modprobe uinput && sudo udevadm trigger
```

**Which GPU encodes.** `[stream] encoder` in `~/.config/nova/nova.toml` is `"auto"` (NVENC when NVIDIA's driver is there, else VA-API), `"nvenc"` or `"vaapi"`. A PC with an NVIDIA card on nouveau (an Ubuntu live USB, for example) has no NVIDIA encoder; enable the integrated GPU in the BIOS to stream through VA-API there. With `host_audio` off (Moonlight's "play audio on host" unchecked, the default), the host's speakers go quiet for the stream and come back after it.

---

## Configuration — `nova.toml`

Auto-generated on first run alongside `nova-server.exe`:

```toml
[stream]
width                = 1920    # VDD boot resolution (Moonlight overrides per-session)
height               = 1080
bitrate_kbps         = 15000
fps                  = 60
codec                = "h264"  # "h264" | "hevc" | "av1"
encoder              = "auto"  # "auto" | "nvenc" | "amf" | "qsv" — which GPU encodes.
                               # auto = the primary GPU if its vendor runtime is
                               # installed, else NVIDIA → AMD → Intel
enable_hdr           = false   # force HDR10 even if VDD capability query is slow
headless_for_all_apps = true   # route apps 2-4 through the VDD (app 5 is always
                               # headless; app 1 always mirrors the physical monitor)
detach_grace_secs    = 600     # how long a vanished client's display is held
                               # (0 = indefinitely). End Stream ignores it.
allow_level6_dpb     = false   # 16-frame DPB at ≤1440p — only if EVERY client
                               # decodes HEVC level 6.0+

[audio]
endpoint_override = ""         # friendly-name substring or endpoint ID of the
                               # device to use as the ghost sink (empty = built-in
                               # list: Steam Streaming Speakers, NVIDIA Virtual Audio)

[network]
fec_percentage = 10            # Reed-Solomon parity % (0 = disabled). 10 covers
                               # the WiFi drops that leave smeared macroblocks an
                               # infinite GOP cannot repair until the intra-refresh
                               # sweep arrives; keyframes get double automatically.
                               # 5 is ample on a wired LAN. Do not go near 20 at
                               # high bitrates — the parity saturates the link.
audio_reserve_kbps = 512       # held back from video for the Opus pipelines
upnp = true                    # ask the router to forward the WAN ports at startup.
                               # Opens exactly two — the relay's TCP port and the
                               # media UDP port — never Echo's LAN control port.
                               # Leases are renewed while Nova runs.
wake_on_lan = true             # turn on Wake-on-LAN on the LAN adapter at startup.
                               # false leaves the adapter as it is; the MAC is
                               # still published for clients that wake it.

[echo]
enabled        = true          # Echo's mutual-TLS control port (LAN only)
port           = 48011
long_term_refs = false         # Echo only: LTR keyframeless repair (off — see config.rs)
still_keyframe = true          # one keyframe when the picture goes still after
                               # real motion (a clock tick or cursor never arms it)
intra_refresh  = true          # rolling repair sweep on 4K Echo sessions

[echo.signaling]
url               = ""         # how THIS HOST reaches the relay. Loopback is right
                               # for a relay on the same machine.
relay_cert_sha256 = ""         # SHA-256 of the relay's TLS certificate
advertise_url     = ""         # how a REMOTE CLIENT reaches the relay, when that
                               # differs. Empty = worked out automatically (the
                               # UPnP address, else this host's LAN address). Set
                               # it if you forwarded a port by hand or your relay
                               # is behind a DNS name — and leave `url` alone.

[hdr]
max_luminance_nits = 1000      # match your TV: HDR600 / HDR1000 / HDR2000
max_cll_nits       = 1000
max_fall_nits      = 400
sdr_white_nits     = 280       # desktop brightness on an HDR client (80 + 4 × slider;
                               # 0 = leave Windows' setting alone)

[bugreport]
repository = "ZeroAetherion/Nova"  # where the tray's "Report an Issue…" files
output_dir = ""                # zip destination; empty = Desktop
```

---

## Installer

`nova.iss` at the project root is the production Inno Setup script. It bundles everything a fresh Windows 10/11 PC needs (no Visual C++ Redistributable: the C runtime is linked statically, which CI enforces on every import) and installs the drivers using the installer's own admin token — no UAC child-process suppression, no internet download required at runtime.

**Build steps:**
```powershell
cargo build --release   # static CRT: .cargo/config.toml + the shim's /MT
# The bundled ViGEmBus installer (downloaded, SHA-256 + signature checked):
.\build-support\fetch-redist.ps1
# Copy pre-extracted VDD package to project root:
Copy-Item -Recurse "C:\VDD.Control.25.7.23" ".\VirtualDisplayDriver"
# Open nova.iss in Inno Setup Compiler and press Compile
# Output: Output\Nova_Setup_<version>.exe (e.g. Nova_Setup_0.1.1.exe)
```

**What the installer does:**
1. Copies `nova-server.exe`, `nova_shim.dll`, `nova-relay.exe` + `install-relay.ps1`, `VirtualDisplayDriver\`, and the licence files (`LICENSE-MIT`, `LICENSE-APACHE`, `THIRD_PARTY_NOTICES.md`, `licenses\`) to `{app}`
2. Runs `nova-server.exe --install-vdd` — Nova creates the `Root\MttVDD` device and installs `MttVDD.inf` itself through SetupAPI, under the installer's elevated token (no `devcon.exe`; an upgrade updates the existing device instead of adding a second). The uninstaller runs `--uninstall-vdd`.
3. Runs `nova-server.exe --install-service` — registers **NovaService** (LocalSystem, auto-start) and removes any legacy scheduled task
4. Installs **ViGEmBus 1.22.0** (virtual Xbox controllers) silently when it is missing, adds four inbound **Windows Defender Firewall** rules (`Nova Server (TCP/UDP)`, `Nova Echo Relay (TCP/UDP)`, program-based, every profile; deleted by name first so upgrades never duplicate them, removed on uninstall), then starts the service, which spawns the Worker (tray icon + PIN dialog) into the current session. Setup waits for both and reports either failure instead of finishing silently.
5. Registers the Echo signalling relay (`NovaEchoRelay`) and fills `[echo.signaling]` in `nova.toml` only where it is blank

**Network changes are disclosed and optional.** The installer's Tasks page lists the two system changes Nova makes on its own, both ticked by default: UPnP port forwarding on the router, and Wake-on-LAN on the PC's network adapter. Unticking either writes `upnp = false` or `wake_on_lan = false` to `nova.toml` (via `nova-server.exe --configure-network`) before the service first starts, so Nova never makes that change.

Upgrades stop the running service/host first so binaries are never locked mid-copy. An optional (opt-in) task can disable the UAC secure desktop for setups that prefer prompts on the normal desktop; the uninstaller restores the Windows default.

---

## Deployment Files

```
nova-server.exe      ← main binary (all modes; must be alongside nova_shim.dll)
nova_shim.dll        ← C++ NVENC/D3D11 shim
nova.toml            ← runtime config (auto-created on first run)
nova.log             ← Worker log   (capture/encode/VDD/audio)
nova-service.log     ← Master log   (networking, pairing, Worker supervision)
nova-input.log       ← input-helper log (secure-desktop injection only)
nova_paired.json     ← per-device trust store, keyed by client-cert SHA-256
VirtualDisplayDriver\← VDD package (bundled by installer)
```

---

## System Requirements

- **OS:** Windows 10 1803+ / Windows 11, or Linux as a preview (see [Linux (preview)](#linux-preview))
- **GPU:** one with a hardware video encoder and its vendor's driver:
  - **NVIDIA (NVENC)** — the reference backend. RTX series recommended for HEVC/HDR10; **RTX 40-series (Ada) or newer required for AV1 encode**
  - **AMD (AMF)** — Radeon GPUs and Ryzen integrated graphics with the Adrenalin driver. *A Ryzen 7 9800X3D's integrated Radeon streams 4K HDR10 HEVC at about 50 fps; integrated Radeon graphics suit up to 4K60 or 1440p120.*
  - **Intel (Quick Sync, oneVPL)** — Arc and Xe integrated graphics with a current Intel driver (oneVPL API 2.10+).
  - **AV1 is offered only when your GPU can encode it.** At startup Nova asks the encoding GPU whether it has an AV1 encoder (NVIDIA RTX 40-series and newer, AMD RDNA 3 and newer, Intel Arc and Core Ultra). If it does not, clients are offered H.264 and HEVC only and pick one of those automatically, so you never get a session that fails because AV1 was negotiated on hardware without it.
  - **Recovering from packet loss:** NVENC repairs most lost frames without a keyframe. AMD and Intel have no equivalent, so a lost frame costs a keyframe. To keep that from flooding the network, a repair that arrives within 250 ms of the previous keyframe waits until 250 ms have passed (it is never dropped). Sessions from Nova's own Echo clients also get a rolling intra-refresh that gradually heals minor damage in between.
  - Ran into a quirk? Choose **Report an Issue…** from Nova's tray icon; it saves a log zip to your Desktop and opens a GitHub issue form to attach it to.
- **VDD:** Bundled in installer (`VDD.Control.25.7.23`) — no manual install needed
- **Gamepad passthrough:** [ViGEmBus](https://github.com/ViGEm/ViGEmBus) (optional — Nova offers to install it on first run)
- **Audio routing:** Steam Streaming Speakers or another virtual audio device (optional — without one, Nova mutes the PC's speakers for the stream when they mute in hardware, and unmutes them afterwards)
- **Echo microphone passthrough:** [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) by VB-Audio Software (donationware). The installer offers it; **without it, microphone passthrough does not work**
- **USB over the network:** [VirtualHere](https://www.virtualhere.com/) (optional, third-party — works alongside Nova and Echo)

---

## Known Limitations

- **H.264 at 4K@120fps** exceeds H.264 decoder Level 5.2 on some clients (e.g. Xbox) — use HEVC or AV1 at high resolutions/refresh rates.
- **AV1 is 8-bit SDR only** for now (Main8). HDR sessions negotiate HEVC Main10; AV1 Main10 is planned.
- **mDNS auto-discovery** may not work across WiFi APs with multicast isolation — add the host IP manually in Moonlight, or the host's address by hand in Echo.
- **Swapping networks (Wi-Fi ↔ 5G) while a session is *detached* can leave a black screen** until the stream is stopped and started again. A live stream hands over cleanly. The bug only hits a client that is away when the network changes: the session reconnects, but the picture does not always come back. Stop and reconnect is the workaround.
- **A phone must see the host on Wi-Fi once before it can stream over cellular.** The public endpoint travels in the mDNS record, and mDNS is local-only — so there is no way for a phone that has never been on the network to learn where to dial. Pair at home, then it works from anywhere.
- **Zero-config WAN needs UPnP enabled on the router**, and cannot work at all behind carrier-grade NAT. Nova detects both and says which; the fallback is a forwarded port plus `advertise_url`.
- **Cursor on the secure desktop** is blended manually on the DDA path (all shape types, SDR + HDR); minor visual differences vs. DWM compositing are possible during UAC/lock-screen interludes.
- **No virtual audio driver is bundled.** MTT's Virtual Audio Driver is code-signed but not Microsoft attestation-signed, so it cannot load under Secure Boot (device problem code 52), and Nova no longer ships it. Steam Streaming Speakers or NVIDIA Virtual Audio serve as the ghost sink instead; do not work around this by disabling Secure Boot.
- **Scheduled-task deployment** (`--install`) still works but cannot capture the secure desktop or lock screen, and does not get the Master/Worker split — the service deployment is required for those.
- **Echo's clients have no Opus packet-loss concealment.** Android's `MediaCodec` exposes no concealment entry point, and the Xbox renders a lost packet as silence too, so a lost audio packet is a 20 ms gap rather than an extrapolated one. Loss is reported separately from silence so the two are never confused. Software PLC is on the backlog.
- **Echo's A/V sync costs input latency** when enabled — it works by holding video back. Off by default; leave it off while playing.
- **Without a virtual sink** (Steam Streaming Speakers or NVIDIA Virtual Audio), Nova captures the PC's default speakers and mutes them for the stream, but only when they mute in hardware (a software mute would silence the captured audio too); otherwise they keep playing. VB-CABLE is deliberately never used as the sink — it is the microphone's endpoint.

---

## Roadmap

| Phase | Description | State |
|---|---|---|
| 1–4 | Core pipeline (DXGI→NVENC→RTP, RTSP, pairing, audio, input) | ✅ Complete |
| 5 | VDD headless orchestration, dynamic resolution | ✅ Complete |
| 6 | HDR10 end-to-end (HEVC Main10, VDD Advanced Color, SEI) | ✅ Complete |
| 7–9 | Deployment, graceful shutdown, VDD boot isolation, perf, installer | ✅ Complete |
| 10–11 | VDD on-demand lifecycle, NVENC quality, congestion control, perf polish | ✅ Complete |
| 12 | IddCx CCD-native resolution switching | ✅ Complete |
| 13 | `/resume` zombie sessions, frameIndex fix, install elevation, boot healing | ✅ Complete |
| 14 | Per-client cert trust, phantom-monitor cleanup, emergency display restore, HDR/120Hz negotiation | ✅ Complete |
| 15 | Secure-desktop capture (WGC↔DDA), SYSTEM launcher service, audio single-owner, AV1 | ✅ Complete |
| **16** | **Master/Worker split, lock-screen streaming + remote PIN entry (SYSTEM input helper), strict frame pacing, universal VDD app routing** | ✅ **Alpha 2.0** |
| 17 | Sign-out stream recovery, detached sessions with hot reconnect, per-session bitrate budget, physical display-mode baseline | ✅ Complete |
| 17.x | Stream integrity (filler off, repair ladder, keyframe-storm gate), 4K120 HDR10 at ~84 Mbps, controller rumble, duplicate input filtering, Wake-on-LAN, boot monitor-wake fix, non-blocking logger, scheduling priority | ✅ Shipped |
| 17.x | 4K120 HDR still screens stay sharp: the still-screen keyframe fires only after real motion, not every 10 s on a ticking clock | ✅ Shipped |
| 17.x | **Beta 3:** AMD AMF and Intel Quick Sync encoders beside NVENC with automatic GPU choice, AV1 capability detection, rate-limited repair keyframes and an H.264 intra-refresh fix on AMD | ✅ Shipped |
| Linux 0–3 | **Linux host**: protocol core on Linux, PipeWire/portal capture, VA-API encoding, uinput, PipeWire audio; NVENC session split for CUDA input. **Streamed on real hardware** (AMD `radeonsi`, Ubuntu 24.04) | ✅ Preview |
| Linux 4 | **NVENC on Linux** through CUDA (with reference-invalidation repair), **ghost audio sink**, click-to-run setup and launchers | ✅ Streamed on hardware (RTX 5070, live USB) |
| Linux 5 | **Log file**, **tray icon**, **`systemd` user unit**, per-user install with launchers and uninstall | 🧪 Built and tested in CI, desktop run owed |
| Linux 6 | **Gamepads** (virtual Xbox 360 pads, rumble, controller mouse mode), the first **Linux Preview** release | 🧪 Built and tested in CI |
| Linux 7 | Zero-copy DMA-BUF into NVENC, HDR | 🔜 After the first real-world logs |
| **Split** | **Echo (Xbox + Android clients) moves to its own repository**, so the Store package builds from client-only code and the host can move toward 2.0 independently | 🔜 Next |
| **2.0 Beta** | **Multi-seat concurrent streaming, per-session display/audio/input isolation, native VirtualHere integration** — see [below](#nova-20-beta--upcoming) | 🔜 Next |
| Later | AV1 Main10/HDR, attestation-signed audio driver | 🔜 Planned |

Echo's own track, numbered separately because it is a parallel product:

| Phase | Description | State |
|---|---|---|
| E1–E5 | Hole punching, relay signalling, sealed media, RUDP tunnel, keyframe gate | ✅ Complete |
| E6 | Android client — JNI bridge, MediaCodec decode, PIN pairing | ✅ Complete |
| E7 | Mouse + keyboard input, own unreliable channel; microphone passthrough | ✅ Complete |
| E8–E9 | Ghost-sink isolation, downstream game audio, A/V sync engine | ✅ Complete |
| E10 | Zero-config LAN discovery (`_echo._tcp`), detached-session reconnect, decoder lifecycle across backgrounding | ✅ Complete |
| E11 | LAN-direct path selection (staged LAN → relay → direct WAN cascade), UPnP zero-config WAN, Wi-Fi ↔ cellular handover | ✅ Complete |
| E12 | Gamepad over Echo, controller rumble (Xbox + Android), keyframeless loss repair with client acks | ✅ Complete |
| **E13** | **Xbox client: 4K120 HEVC / HDR10, game audio, Opus microphone with auto-reconnect + overlay slider, quality presets, Wake-on-LAN, duplicate input filtering — published to the Microsoft Store (`9NBGGQF3D377`)** | ✅ **Shipped** |
| E14 | Software Opus PLC on the clients | 🔜 Planned |

---

## Nova 2.0 Beta — Upcoming

Today one host runs one stream: a single capture/encode pipeline, a single
virtual display, a single Worker in the console session. Nova 2.0 removes that
limit. Several Echo clients will be able to stream **different Windows user
profiles from the same PC at the same time**, while the person at the physical
keyboard keeps working undisturbed.

**Multi-seat concurrent streaming.** Each Echo client signs into its own
independent Windows user session, kept in memory beside the console session,
and streams that isolated profile. The local physical display and the active
desktop are never taken over, re-arranged or locked. Architecturally this is
**N capture pipelines** (one Worker per seat, each bound to its own session)
and not a retargeting of the current one. The Master already owns every socket
and session record, and the Echo RPC already reports `DisplaySeat`s with
`multi_seat: false` as the hook for this.

**Per-session display, audio and input isolation.** Each seat gets its own
virtual display, its own audio endpoint (game audio out and microphone in), and
its own controller and HID input path. A seat's input lands only in its own
session, its audio is captured only from its own endpoint, and its display
lives only on its own desktop. No routing decision is shared between seats, and
nothing a seat does reaches the console session.

**Native VirtualHere USB-over-IP integration.** USB devices get attached and
routed per session, so a remote client, including an Xbox, gets isolated,
low-latency peripheral passthrough: a wheel, a flight stick or a wireless
dongle appears only in that client's session, with no input bleeding into
another seat or onto the local desktop. Today VirtualHere runs alongside Nova
as a separate tool ([see above](#usb-peripherals-over-the-network--virtualhere)).
Nova will support VirtualHere, not bundle it: VirtualHere will still be
obtained from, and licensed by, its publisher.

---

## License

Nova and Echo are licensed under either of

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option. Copyright (c) 2026 Bobby "Zero" Spicer.

Unless you explicitly state otherwise, any contribution you intentionally
submit for inclusion in this project, as defined in the Apache-2.0 license,
is dual licensed as above, without any additional terms or conditions.

### Credits and third-party software

Nova stands on other people's work. The headless virtual monitor is the
[Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
by MikeTheTech and contributors (MIT). NVENC encoding uses NVIDIA's Video Codec
SDK (MIT), AMD encoding uses AMD's AMF headers (MIT) and Intel encoding uses
Intel's libvpl dispatcher (MIT). Echo for Xbox decodes with [FFmpeg](https://ffmpeg.org) (LGPL-2.1) and
encodes the microphone with [Opus](https://opus-codec.org) (BSD). Hundreds of
open-source Rust crates do the rest. Every component, its licence and its
authors are listed in **[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)**.

Software that Nova *supports* but does not include (VirtualHere, ViGEmBus,
VB-Audio Virtual Cable, Steam Streaming Speakers) comes from its own publisher
under its own licence. Nova does not distribute or license it.

### Code signing policy

Free code signing provided by [SignPath.io](https://signpath.io), using a certificate by [SignPath Foundation](https://signpath.org).

- **Committers and reviewers:** [Bobby "Zero" Spicer (@ZeroAetherion)](https://github.com/ZeroAetherion)
- **Approvers:** [Bobby "Zero" Spicer (@ZeroAetherion)](https://github.com/ZeroAetherion)
- **Privacy policy:** [PRIVACY.md](PRIVACY.md). Nova and Echo collect no data. The network traffic they generate (STUN address lookups with Google and Cloudflare, the signalling relay on your own PC, UPnP requests to your router, mDNS on your local network) is listed there.

Only binaries built from this repository's source are signed, and every release is approved by hand before signing. Third-party binaries that ship with Nova, such as the Virtual Display Driver, keep their publishers' own signatures.

### Security and privacy

Nova's service runs as SYSTEM, so please report vulnerabilities privately; see
[SECURITY.md](SECURITY.md). Nova and Echo collect no data; see
[PRIVACY.md](PRIVACY.md).

NVIDIA, GeForce, GameStream and NVENC are trademarks of NVIDIA Corporation; AMD,
Radeon and Ryzen are trademarks of Advanced Micro Devices, Inc.; Intel, Arc and
Quick Sync are trademarks of Intel Corporation; Xbox and Windows are trademarks
of Microsoft. Nova is an independent project, not affiliated with or endorsed by
NVIDIA, AMD, Intel, Microsoft, VirtualHere or the Moonlight
project.
