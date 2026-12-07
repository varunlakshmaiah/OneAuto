# oneauto-power request bytes

OneAuto asks root's `oneauto-power` for things by writing one byte into its FIFO. The byte is defined in three places that
must agree: `byte()` in `crates/oneauto/src/power/mod.rs` (and its `request_is_one_byte_and_never_blocks` test, which
fails on a duplicate), the `case $r in` arms of `buildroot/board/oneauto/rootfs-overlay/usr/sbin/oneauto-power`, and the
expected list in `buildroot/board/oneauto/test-rootfs.sh` (which also fails on two arms for one byte and checks the Rust
and shell sets are equal). Anything else written is ignored.

All 25 lowercase letters a to y are in use. **A new request must take an uppercase letter or a digit** (or `z`, held below).
Add it here, in the three places above and in the test-rootfs.sh expected string.

| Byte | Request | Owner feature |
|------|---------|---------------|
| a | AmpOn | f-install (amplifier remote-on) |
| b | SupportCopy | f-install (support bundle to the boot partition) |
| c | StartCan | vehnet (CAN process, oneauto-canup) |
| d | Devices | devices (hw file: clock module, GNSS UART, GPIO) |
| e | StartMedia | decoder isolation 0.17.0 (oneauto-mediad) |
| f | StartRadio | f-radio |
| g | GnssClock | drive (clock from GNSS) |
| h | StartHdmi | HDMI display helper |
| i | Parts | vehicle parts (second knob and fan pins) |
| j | PairDashcam | cameras (dashcam drive "Use this drive") |
| k | NewPassphrase | security audit M1 (new hotspot passphrase) |
| l | free | reserved: storage mode end (feat/storage-fix) |
| m | AmpOff | f-install |
| n | StartMesh | f-mesh |
| o | StartObd | S-H2 (OBD broker) |
| p | PowerOff | core |
| q | StartNav | offline navigation (oneauto-navd) |
| r | Reboot | core |
| s | StartSensors | drive |
| t | RdsClock | f-radio |
| u | StartBtAudio | M5 (Bluetooth decoder) |
| v | StartSpeech | spoken directions |
| w | StartNet | N-1 (Wi-Fi internet) |
| x | CopyTrack | g-mapproc (GPX copy) |
| y | StartMaps | g-mapproc (map reader) |
| z | free | reserved: storage mode start (feat/storage-fix) |
| J | ForgetDashcam | cameras (forget the dashcam drive) |
