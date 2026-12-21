Nova — Linux test bundle
========================

A portable build of the Nova host for x86_64 Linux. It runs straight from
this folder, or nova-install.sh installs it (with launchers, a tray icon and
start-at-sign-in) on any distribution: it installs the packages Nova needs
with apt, dnf, pacman or zypper. On Debian, Ubuntu and Pop!_OS the .deb
(nova-server_<version>_amd64.deb, `sudo apt install ./nova-server_*.deb`)
does the same as a package.

  nova-install.sh       the universal installer (./nova-install.sh --help)
  Nova Setup.desktop    click-to-run setup (see "The quick way" below)
  nova-setup.sh         nova-install.sh for your user, in a terminal window
  nova-launch.sh        Nova: start the host in the background (icon by the clock)
  nova-host.sh          run the host in a terminal window, showing its log
  nova-pair.sh          Nova Pair: a dialog for the PIN a client shows
  nova-log.sh           Nova Log: open nova.log (--folder: its folder, --follow: live)
  nova-probe.sh         Nova Probe: test-probe.sh in a window
  nova-uninstall.sh     remove a user install (keeps pairings and the log)
  nova-term.sh          shared by the scripts above
  nova.png              the launchers' icon
  nova-server           the host (Master + Worker in one process)
  libnova_vaapi.so      the VA-API encoder (AMD + Intel), found beside nova-server
  test-probe.sh         first-boot check: what works on this PC, and what to fix
  60-nova-uinput.rules  udev rule that lets your user drive remote mouse/keyboard
  BUILD-INFO.txt        commit, build system, minimum glibc, library needs
  SHA256SUMS            checksums of the files above


The quick way (no typing)
-------------------------
  1. Copy the .tar.gz to your home folder (not a FAT/NTFS stick),
     double-click it and choose Extract.
  2. Open the folder, right-click nova-setup.sh and choose "Run as a
     Program". (On a desktop that launches .desktop files, opening
     "Nova Setup.desktop" does the same; GNOME may ask you to right-click it
     and choose "Allow Launching" first.)
     A terminal opens and Nova Setup:
       - installs what Nova needs if missing: libva, Opus, PipeWire with
         WirePlumber, xdg-desktop-portal, your GPU's VA-API driver, zenity
         and notify-send,
       - installs the uinput rule so remote mouse, keyboard and pads work,
       - installs Nova in ~/.local/lib/nova (and ~/.local/bin/nova-server),
       - adds Nova, Nova Pair, Nova Log and Nova Probe to the app grid,
       - runs the probe.
     It asks for your password for the system changes (a live USB does not).
  3. Start "Nova" from the app grid. The first time it asks whether Nova
     should start whenever you sign in (the icon by the clock changes it
     later), and the host asks which screen to share: pick it and allow it.
  4. Start pairing on the client: a PIN dialog opens on this desktop; type
     the PIN the client shows. (Nova Pair does the same, any time.)

Nova Setup is safe to run again; it skips what is already done, and running
it from a newer bundle updates the installed copy (a Nova running from its
sign-in unit restarts onto the new version).

For every user of the PC instead: `./nova-install.sh --system` (/usr/local).
To build an image: `./nova-install.sh --system --prefix=/usr --destdir=DIR`.


Controllers
-----------
A controller on the client becomes a virtual Xbox 360 pad on this PC (one
per controller, up to four), so games, Steam and Proton see an ordinary
wired Xbox 360 pad. Rumble goes back to the client's controller. Start+Select
together switch the pad to driving the mouse (right stick moves, right
trigger clicks, left trigger right-clicks) and back. Pads use the same udev
rule as the keyboard and mouse.


The log, the tray icon and start-at-sign-in
-------------------------------------------
Nova writes everything to nova.log in its settings folder:

  ~/.config/nova/nova.log         (nova-server log-path prints it)

Open it with the Nova Log launcher, the tray icon's View Log, or right-click
any Nova launcher → View Log / Open Log Folder. Each line starts with the
time; it rotates at 16 MB (nova.log.1, nova.log.2). That file is the one to
send with a bug report.

The tray icon (by the clock) shows whether a client is streaming and has
End Stream, Pair Device, View Log, Open Log Folder, Start Nova When I Sign
In, Clear Paired Devices and Quit Nova. KDE Plasma shows it as is; Ubuntu's
GNOME shows it through its AppIndicator extension (on by default). Other
GNOME desktops need the "AppIndicator and KStatusNotifierItem Support"
extension; without one Nova runs the same, just with no icon.

Start at sign-in is a systemd user unit (~/.config/systemd/user/nova.service):

  nova-server service install     start at sign-in, and now
  nova-server service uninstall   stop starting at sign-in
  nova-server service status      installed? enabled? running?
  journalctl --user -u nova       the journal's copy of the log

Quit Nova in the tray stops it until the next sign-in (or the Nova launcher).

Everything below is the same thing by hand, in a terminal.

Built on Ubuntu 24.04 (glibc 2.39). Runs on any distribution at least that new
that has these standard libraries (a normal GNOME or KDE desktop already does):

  libpipewire-0.3, libopus, libva + libva-drm, and a VA-API driver for the GPU
  (Mesa's radeonsi for AMD, intel-media-driver for Intel).

NVIDIA GPUs encode with NVENC through NVIDIA's own driver (not nouveau);
no NVIDIA library is needed to START, so the same bundle runs everywhere. A
live USB can use it with Secure Boot turned off and the proprietary driver
installed (confirmed on a GeForce RTX 5070); otherwise test NVENC on an
installed system.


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
dialog, 2 minutes to answer); later starts reuse it. Logs go to the terminal
and to ~/.config/nova/nova.log.
To pair a Moonlight or Echo client, start pairing on the client, then in a
second terminal:

  ./nova-server pin 1234          (the PIN the client shows)

Other commands:  ./nova-server probe    ./nova-server browse    ./nova-server --help

Settings and pairings live in ~/.config/nova (or $NOVA_DATA_DIR).
Force the test pattern with NOVA_CAPTURE=test-pattern; pick a GPU with
NOVA_RENDER_NODE=/dev/dri/renderD129.
