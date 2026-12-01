# Off-grid messaging with a Meshtastic board

OneAuto can send and receive short text messages and share positions with other people on a LoRa mesh, with no phone
network and no internet. It does this through a small radio board plugged into the head unit's USB port. OneAuto is only
the screen and keyboard; the board does the radio.

**This is not an emergency service.** An SOS from OneAuto reaches only other mesh users within radio range (and the
nodes that relay for them). It does not call the police, an ambulance or any control room. Tell someone where you are
going and when you will be back, and carry a means of calling for help that does reach the emergency services.

## What to buy

An ESP32 or nRF52 LoRa board supported by the Meshtastic firmware (see meshtastic.org's supported-hardware list), made for
the 865-867 MHz band, with a USB port and an antenna connector. Get the 868 MHz variant, labelled for 868/915 or "EU868";
in India the licence-free band is 865-867 MHz. Boards of the "Heltec V3", "LilyGO T-Beam / T-Echo" and "RAK WisBlock" kinds
are the common ones; any listed board works. Buy a proper antenna for the band (a 1/4 wave stub is the minimum).
Never power a LoRa board without its antenna fitted: it can damage the radio.

## Setting the board up (on another computer)

1. Flash the Meshtastic firmware with the Meshtastic web flasher (flasher.meshtastic.org) from a Chrome-type browser, or
   the Meshtastic command line tool. Choose your board and the latest stable firmware.
2. Plug it into OneAuto's USB port. On Settings > Vehicle > Devices, press **Detect hardware**: the mesh radio row shows the board it found (it needs no Add). Boards with an Espressif native USB, nRF52 (Adafruit, Nordic), Seeed or CP210x chip are recognised by their USB vendor; a board with a CH340 chip (some older Heltec and T-Beam boards) looks like an OBD-II adapter, so open the mesh radio's panel there, tap its USB serial port (for example "ttyUSB0") until it says "the mesh radio", then unplug the board and plug it in again. The same rows can keep a port the OBD-II adapter's (a CP210x adapter would otherwise go to the mesh radio). The role is kept by the port's name, which follows the order the boards were plugged in: with two USB serial boards, plug them in the same order.
3. OneAuto shows the node's name, firmware and region. **Set the region to India.** Until a region is set the board does
   not transmit. If it shows any other region, OneAuto warns you: you are responsible for using the right band and power.
   On the Messages page, Radio shows this. OneAuto only changes the region when you confirm, and only to India; it never changes any other radio setting. Set
   anything else (channels, transmit power, role) from the Meshtastic app on your phone.

## Antenna and placement

Range is almost entirely about the antenna's height and a clear view. Mount the antenna outside or near a window, as high
as you can, vertical, away from metal. A board inside a metal car body works for short distances only. At home, a board
on a roof or hilltop with a cable to the head unit does far better than one in the dashboard.

## Range, honestly

Over open ground or between hilltops with a line of sight, several kilometres to tens of kilometres is realistic. In hilly,
wooded or built-up country, expect hundreds of metres to a few kilometres. Messages hop through other nodes (relays), so
the more people on the mesh, the further a message goes; with nobody else nearby, you reach nobody. A message can fail: the
page shows each one as sent, acknowledged or failed. Do not rely on it.

## Privacy

The default channel is public: anyone with a Meshtastic board in range on the same settings can read what you send, and
see your name and, if you share it, your position. Newer firmware encrypts direct messages to the recipient, but older does not;
do not count on it. Do not send anything private on the public channel. Position sharing is off or on
request unless you choose periodic; the SOS shares your position on purpose.

## Using it

- **Messages** (Apps): the node list shows each node's name, when it was last heard, signal, and its distance and
  direction from you if both positions are known. Open the channel for everyone in range, or a node for a direct message.
  Use the on-screen keyboard, or press one of the **quick messages** ("I am safe", "Need help at my position", "On my way";
  edit the list on the page).
- **SOS**: press SOS and confirm. OneAuto sends the help message with your position on the channel, then repeats it every
  two minutes (at most 30 times) until you cancel. The page says plainly that it is on.
- A new message shows in the alert strip and a count on the Messages app.

- **Position sharing** is on the Messages page under Radio: off, on request (Send my position now) or every 15 minutes.
- With no board and no radio process, the Messages page runs a **simulated mesh** (marked SIMULATED) so you can try it.
