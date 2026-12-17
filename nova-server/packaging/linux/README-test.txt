Nova — Linux test bundle
========================

A portable build of the Nova host for x86_64 Linux. The host itself runs
from this folder; Nova Setup only adds the system pieces listed below.

  Nova Setup.desktop    click-to-run setup (see "The quick way" below)
  nova-setup.sh         the same setup as a script
  nova-host.sh          Nova Host: run the host in a terminal window
  nova-pair.sh          Nova Pair: a dialog for the PIN a client shows
  nova-probe.sh         Nova Probe: test-probe.sh in a window
  nova-term.sh          shared by the four scripts above
  nova-server           the host (Master + Worker in one process)
  libnova_vaapi.so      the VA-API encoder (AMD + Intel), found beside nova-server
  test-probe.sh         first-boot check: what works on this PC, and what to fix
  60-nova-uinput.rules  udev rule that lets your user drive remote mouse/keyboard
  BUILD-INFO.txt        commit, build system, minimum glibc, library needs
  SHA256SUMS            checksums of the files above


The quick way (no typing)
-------------------------
  1. Copy nova-linux-test.tar.gz to your home folder (not a FAT/NTFS stick),
     double-click it and choose Extract.
  2. Open the nova-linux-test folder, right-click nova-setup.sh and choose
     "Run as a Program". (On a desktop that launches .desktop files, opening
     "Nova Setup.desktop" does the same; GNOME may ask you to right-click it
     and choose "Allow Launching" first.)
     A terminal opens and Nova Setup:
       - installs libva2, libva-drm2 and your GPU's VA-API driver if missing
         (and zenity, for the PIN dialog),
       - installs the uinput rule so remote mouse and keyboard work,
       - adds Nova Host, Nova Pair and Nova Probe to the app grid and the desktop,
       - runs the probe.
     It asks for your password for the system changes (a live USB does not).
  3. Start Nova Host. The first start asks which screen to share: pick it
     and allow it.
  4. Start pairing on the client, then open Nova Pair and type its PIN.

The desktop icons may need "Allow Launching" (right-click) once each.
Nova Setup is safe to run again; it skips what is already done.

Everything below is the same thing by hand, in a terminal.

Built on Ubuntu 24.04 (glibc 2.39). Runs on any distribution at least that new
that has these standard libraries (a normal GNOME or KDE desktop already does):

  libpipewire-0.3, libopus, libva + libva-drm, and a VA-API driver for the GPU
  (Mesa's radeonsi for AMD, intel-media-driver for Intel).

NVIDIA GPUs encode with NVENC through NVIDIA's own driver (not nouveau);
no NVIDIA library is needed to START, so the same bundle runs everywhere. A
live USB usually cannot load NVIDIA's driver (Secure Boot), so test NVENC on
an installed system.


1. Check the PC
---------------
  tar xzf nova-linux-test.tar.gz      (into your home folder, NOT onto a FAT/NTFS stick)
  cd nova-linux-test
  ./test-probe.sh

  READY      exit 0   hardware encoding (NVENC or VA-API) + screen capture are available
  PARTIAL    exit 1   Nova runs, but streams its test pattern (see the FAIL lines)
  NOT READY  exit 2   a library is missing or libnova_vaapi.so failed to load

Each FAIL line names the package that fixes it for your distribution.

Booting an Ubuntu 24.04 live USB ("Try Ubuntu")? The live image leaves out
three packages a normal install usually has. Install them, then re-run the
probe:

  sudo apt update
  sudo apt install libva2 libva-drm2 mesa-va-drivers

(mesa-va-drivers is the AMD driver; for Intel add intel-media-va-driver.)
Packages installed in a live session are lost at reboot unless the USB was
made with a persistent partition.

Confirmed working on real hardware: Ubuntu 24.04.5 LTS, GNOME, Ryzen 7
9800X3D integrated Radeon (radeonsi): H.264 + HEVC encoding, screen capture
through the ScreenCast portal, PipeWire audio, and remote keyboard/mouse.


2. Remote mouse and keyboard (once, needs root)
------------------------------------------------
  sudo cp 60-nova-uinput.rules /etc/udev/rules.d/
  sudo udevadm control --reload && sudo modprobe uinput && sudo udevadm trigger
  echo uinput | sudo tee /etc/modules-load.d/nova-uinput.conf    (load it at every boot)

Then log out and back in.


3. Run the host
---------------
  ./nova-server

The first start asks for screen-share permission on the desktop (the portal
dialog, 2 minutes to answer); later starts reuse it. Logs go to the terminal.
To pair a Moonlight or Echo client, start pairing on the client, then in a
second terminal:

  ./nova-server pin 1234          (the PIN the client shows)

Other commands:  ./nova-server probe    ./nova-server browse    ./nova-server --help

Settings and pairings live in ~/.config/nova (or $NOVA_DATA_DIR).
Force the test pattern with NOVA_CAPTURE=test-pattern; pick a GPU with
NOVA_RENDER_NODE=/dev/dri/renderD129.
