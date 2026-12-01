# Version pins for Buildroot's own packages (R70), read through BR2_PACKAGE_OVERRIDE_FILE before package/*/*.mk.
# external.mk comes after them, too late: generic-package has already fixed the version, download name and build
# directory. "override" keeps rpi-firmware.mk's own assignment from winning.
# 6f0881cb is the firmware Pi OS Lite 2026-10-06 ships; its extra/git_hash is the kernel commit cff533ae.
override RPI_FIRMWARE_VERSION = 6f0881cba8bea8ec24956a5718714730e9936ec5
# devices (docs/user/drive-sensors.md): the tyre sensors' radio. The maintainer's RTL-SDR Blog V4 (R828D tuner, HF upconverter)
# needs the rtl-sdr-blog fork of librtlsdr, not steve-m's; its newest release, V1.4.0 (August 2026: V3, V4 with the
# R828D, V4L with the R828S), hashed in patches/librtlsdr/librtlsdr.hash. It still serves ordinary RTL2832U sticks.
override LIBRTLSDR_VERSION = aed0ea19f3a273370a13c9009b96313c75d54c7b
override LIBRTLSDR_SITE = $(call github,rtlsdrblog,rtl-sdr-blog,$(LIBRTLSDR_VERSION))
