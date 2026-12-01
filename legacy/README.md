# Legacy: the Raspberry Pi OS path

Before the Buildroot image (`buildroot/`), OneAuto ran on Raspberry Pi OS Lite: a card seeded with cloud-init
(`image/prepare-bootfs.sh`), a first-boot tuning script (`image/m4-tune.sh`), a systemd unit and udev rule
(`system/`), and a deploy script that built OneAuto on the Pi (`tools/deploy.sh`).

This path is no longer maintained. The files stay because the Buildroot tests compare against them
(`buildroot/board/oneauto/test-rootfs.sh` reads the unit, the udev rule and the EEPROM values;
`tools/test-br-config.sh` reads `image/config.txt.append`), and their own shell tests still run in `tools/ci-shell.sh`.
