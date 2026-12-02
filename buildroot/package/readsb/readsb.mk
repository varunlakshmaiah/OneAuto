################################################################################
#
# readsb
#
################################################################################

# Newest tag at 0.15.0 (v3.16.22). oneauto-radio (arbiter.rs ADSB) runs /usr/bin/readsb with --device-type rtlsdr
# --write-json: aircraft.json is the only output the radio reads.
READSB_VERSION = v3.16.22
READSB_SITE = $(call github,wiedehopf,readsb,$(READSB_VERSION))
READSB_LICENSE = GPL-3.0+
READSB_LICENSE_FILES = COPYING
READSB_DEPENDENCIES = host-pkgconf librtlsdr libusb zlib zstd
# No git in the tree: the Makefile's git calls fail harmlessly and the version file is used. Only the RTL-SDR
# front end and no ncurses screen (DISABLE_INTERACTIVE); the target is readsb alone (viewadsb is a copy of it).
READSB_MAKE_OPTS = RTLSDR=yes DISABLE_INTERACTIVE=yes OPTIMIZE="$(filter-out -D_FORTIFY_SOURCE=%,$(TARGET_CFLAGS))"

define READSB_BUILD_CMDS
	$(TARGET_MAKE_ENV) $(MAKE) -C $(@D) CC="$(TARGET_CC)" $(READSB_MAKE_OPTS) readsb
endef

define READSB_INSTALL_TARGET_CMDS
	$(INSTALL) -D -m 0755 $(@D)/readsb $(TARGET_DIR)/usr/bin/readsb
endef

$(eval $(generic-package))
