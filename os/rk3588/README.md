# RK3588 firmware layer

Everything that turns the public FriendlyElec RK3588 Buildroot SDK into the RustKVM
system image. The SDK itself is never forked or vendored; `scripts/build-firmware.sh`
checks it out at the commits pinned here and applies the rest.

| Path | Contents |
| --- | --- |
| `manifest.xml` | `repo` manifest: every SDK project at an exact commit on `github.com/friendlyarm` |
| `patches/<project>/NNNN-*.patch` | Changes to SDK projects, applied in order with `git apply` |
| `rootfs-overlay/` | Files copied into the root filesystem (init scripts, network config) |

The build also adds two things that are not in the tree: the `rustkvm_app` binary and
`/etc/rustkvm-release` with the firmware version. The binary ships in the rootfs as
`/usr/lib/rustkvm/rustkvm_app`, because `/userdata` is a separate partition that starts
empty and is mounted over the rootfs directory; `S99rustkvm` copies it to
`/userdata/rustkvm/bin/` on first boot and whenever userdata has been wiped.

`/etc/init.d/S00userdata` mounts that partition, the one on the disk the system booted
from when a microSD card and the eMMC both carry an image. The stock initramfs would
instead put an overlayfs over the whole rootfs with its upper directory on userdata, and
`/etc/.overlayfs.disabled` turns that off: once the rootfs partition is rewritten
(update, `dd`) the overlay refuses to mount ("failed to verify upper root origin"), the
device boots the bare rootfs and all settings look wiped; and while it does mount, stale
copies of system files in the upper directory shadow the updated rootfs.
On a unit that still has the overlay layout, `S00userdata` moves `root/userdata/*` to
the top of the partition once and keeps the rest under `/userdata/.overlay-old/`.

## What the patches do

| Project | Change |
| --- | --- |
| `buildroot` | dhcpcd privsep seccomp allows `dup3` (SIGSYS at boot); chrony drift file ownership |
| `kernel` | `nanopi6_linux_defconfig`: NBD built in (virtual media), USB UAC2 gadget |
| `scripts/sd-fuse` | keeps `/etc/.overlayfs.disabled` in the image |
| `device/friendlyelec` | installs `rustkvm-files` (this overlay) and disables the stock dropbear service |
| `buildroot` | Headless defconfig: only what `rustkvm_app` and the boot scripts use (MPP/RGA, the GStreamer plugins the app loads, ALSA, chrony, dhcpcd, dropbear). No Weston, Chromium, Mali, NPU, ISP, PulseAudio, Bluetooth, OTA engine, uvc-gadget, benchmarks or fonts. `gst.sh` turns on RGA in videoconvert |
| `device/friendlyelec` | `rustkvm-slim` runs last and deletes what the SDK installs unconditionally (prebuilt tools in `/usr/local/bin`, fonts, demo media, PulseAudio and usbdevice leftovers); drops the PulseAudio and usbdevice overlays |

## Changing the SDK

Work in the SDK checkout the script created (`$RUSTKVM_SDK_DIR`, default
`~/rustkvm-sdk/rk3588`), then bring the change back here:

```bash
# one project, uncommitted change → new patch
git -C ~/rustkvm-sdk/rk3588/kernel diff > os/rk3588/patches/kernel/0002-short-description.patch

# committed changes on top of the pinned commit
git -C ~/rustkvm-sdk/rk3588/buildroot format-patch --no-signature \
    -o os/rk3588/patches/buildroot --start-number 3 HEAD~1
```

Rerun `scripts/build-firmware.sh patch build collect`; the patch step resets each
patched project to its pinned commit first, so a patch that no longer applies fails
loudly instead of stacking.

To move to newer SDK commits, edit the `revision` of the project in `manifest.xml`
(the `upstream` attribute names the branch it follows), run the `sync` and `patch`
steps, and refresh any patch that stops applying.
