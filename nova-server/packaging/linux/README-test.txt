Nova — Linux test bundle
========================

A portable build of the Nova host for x86_64 Linux. Nothing is installed:
everything runs from this folder.

  nova-server           the host (Master + Worker in one process)
  libnova_vaapi.so      the VA-API encoder (AMD + Intel), found beside nova-server
  test-probe.sh         first-boot check: what works on this PC, and what to fix
  60-nova-uinput.rules  udev rule that lets your user drive remote mouse/keyboard
  BUILD-INFO.txt        commit, build system, minimum glibc, library needs
  SHA256SUMS            checksums of the files above

Built on Ubuntu 24.04 (glibc 2.39). Runs on any distribution at least that new
that has these standard libraries (a normal GNOME or KDE desktop already does):

  libpipewire-0.3, libopus, libva + libva-drm, and a VA-API driver for the GPU
  (Mesa's radeonsi for AMD, intel-media-driver for Intel).

No NVIDIA library is ever needed to START; NVENC on Linux is not wired in yet,
so an NVIDIA-only PC streams the test pattern for now.


1. Check the PC
---------------
  tar xzf nova-linux-test.tar.gz      (into your home folder, NOT onto a FAT/NTFS stick)
  cd nova-linux-test
  ./test-probe.sh

  READY      exit 0   hardware encoding + screen capture are available
  PARTIAL    exit 1   Nova runs, but streams its test pattern (see the FAIL lines)
  NOT READY  exit 2   a library is missing or libnova_vaapi.so failed to load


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
