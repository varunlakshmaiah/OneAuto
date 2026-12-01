################################################################################
#
# rpi-eeprom
#
################################################################################

# R83: the newest BCM2711 release at M4b (tag v2026.10.30-2711-0138c0, commit 236b4406), and the newest image in its
# firmware-2711/default, the channel rpi-eeprom-update uses by default. post-image.sh makes pieeprom.upd from it.
RPI_EEPROM_VERSION = v2026.10.30-2711-0138c0
RPI_EEPROM_SITE = $(call github,raspberrypi,rpi-eeprom,$(RPI_EEPROM_VERSION))
RPI_EEPROM_IMAGE = firmware-2711/default/pieeprom-2026-10-30.bin
RPI_EEPROM_LICENSE = BSD-3-Clause (tools), Raspberry Pi binary licence (firmware)
RPI_EEPROM_LICENSE_FILES = LICENSE
# rpi-eeprom-config is Python; post-image.sh runs it with this python3.
RPI_EEPROM_DEPENDENCIES = host-python3
RPI_EEPROM_INSTALL_TARGET = NO
RPI_EEPROM_INSTALL_IMAGES = YES

define RPI_EEPROM_INSTALL_IMAGES_CMDS
	$(INSTALL) -D -m 0644 $(@D)/firmware-2711/default/recovery.bin $(BINARIES_DIR)/rpi-eeprom/recovery.bin
	$(INSTALL) -D -m 0644 $(@D)/$(RPI_EEPROM_IMAGE) $(BINARIES_DIR)/rpi-eeprom/pieeprom.bin
	$(INSTALL) -D -m 0755 $(@D)/rpi-eeprom-config $(BINARIES_DIR)/rpi-eeprom/rpi-eeprom-config
	$(INSTALL) -D -m 0755 $(@D)/rpi-eeprom-digest $(BINARIES_DIR)/rpi-eeprom/rpi-eeprom-digest
endef

$(eval $(generic-package))
