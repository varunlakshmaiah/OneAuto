# OneAuto's BR2_EXTERNAL makefile. Version pins live in board/oneauto/pins.mk, which is read earlier.

# Only the radio and firewall modules linux.fragment asks for (R111; R70 had none), and in the dev kernel also
# linux-dev.fragment's (its USB gadget): the fragments the profile's defconfig names. bcm2711_defconfig has 1326
# modules, more with defaults, so after the fragments are merged into a full .config every =m in it is dropped, then
# the fragments' own are put back. The olddefconfig that follows raises what those select to modules again. Symbols
# bcm2711 gets only through a module's select or imply (CONFIG_UNIX via 9P, CONFIG_THERMAL) are written out in that
# .config, so they stay. tools/br.sh check-kernel checks the result against the fragments. The car's defconfig names
# only board/oneauto/linux.fragment.
ONEAUTO_LINUX_MODULES = $(shell sed -n 's/^\(CONFIG_[A-Za-z0-9_]*\)=m$$/\1/p' $(LINUX_KCONFIG_FRAGMENT_FILES))
define ONEAUTO_LINUX_ONLY_RADIO_MODULES
	$(SED) 's/^\(CONFIG_[A-Za-z0-9_]*\)=m$$/# \1 is not set/' $(LINUX_DIR)/.config
	$(foreach s,$(ONEAUTO_LINUX_MODULES),$(call KCONFIG_SET_OPT,$(s),m)$(sep))
endef
PACKAGES_LINUX_CONFIG_FIXUPS += $(ONEAUTO_LINUX_ONLY_RADIO_MODULES)$(sep)

# R129: post-build.sh makes /var/lib/bluetooth a link to the data partition, which points nowhere at build time; BlueZ's install runs
# mkdir -p on it, so a reinstall (make bluez5_utils-rebuild) would fail on the link.
define ONEAUTO_BLUEZ_UNLINK_STORAGE
	[ ! -L $(TARGET_DIR)/var/lib/bluetooth ] || rm -f $(TARGET_DIR)/var/lib/bluetooth
endef
BLUEZ5_UTILS_PRE_INSTALL_TARGET_HOOKS += ONEAUTO_BLUEZ_UNLINK_STORAGE

# legal-info checks each licence file against every hash file of its package, and Buildroot's own linux and
# linux-headers hashes are its stock kernels': the pinned kernel's LICENSES/preferred/GPL-2.0 is a newer text, so it
# would fail. Only our hash files, which pin the tarball and its licence files, apply to the pinned kernel (R70, R75).
LINUX_HASH_FILES = $(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/patches/linux/linux.hash
LINUX_HEADERS_HASH_FILES = $(BR2_EXTERNAL_ONEAUTO_PATH)/board/oneauto/patches/linux-headers/linux-headers.hash

# f-install (the dev image's SSH stall, CHANGELOG.md §7): dropbear refuses a sixth unauthenticated
# connection from one address until one of the five ends, and an unauthenticated one may wait AUTH_TIMEOUT (300 s)
# before it does: a few connections stuck while the card flushes a large copy then lock the Mac out for about five
# minutes. Twenty per address and 60 s: still a bound, no longer a lock-out. localoptions.h overrides
# default_options.h and sysoptions.h's guarded values (dropbear's own rule); to check at the integration build.
define ONEAUTO_DROPBEAR_UNAUTH
	echo '#define MAX_UNAUTH_PER_IP 20' >>$(@D)/localoptions.h
	echo '#define AUTH_TIMEOUT 60' >>$(@D)/localoptions.h
endef
DROPBEAR_POST_PATCH_HOOKS += ONEAUTO_DROPBEAR_UNAUTH

# OneAuto's own packages: rpi-eeprom (R83).
include $(sort $(wildcard $(BR2_EXTERNAL_ONEAUTO_PATH)/package/*/*.mk))

# R85a: post-build.sh runs host-fontconfig's fc-cache on the target. It has no Kconfig symbol; Buildroot's Makefile adds
# host-localedef the same way.
PACKAGES += host-fontconfig
