# OneAuto owner's manual

How to use the unit, screen by screen. It describes the software of `int` at 0.12.0-pre1. Pages added in 0.12
(Map, Messages, Emergency, Camera, Radio, Bluetooth music) have never been run on hardware. Each section ends with
**Verified on hardware: yes / no**. "Yes" means the maintainer's Pi (dev image, on the desk) as recorded in `CHANGELOG.md`
(0.11.0) and README.md. Nothing has been checked in the car.

## The rail and Home

The rail runs down the left edge on every page except the splash and the projection. Its keys, top to bottom:
**Home**, **Auto** (Android Auto; shows **Full** while a phone projects), **Media**, **Phone**, one **pinned app**
(Vehicle by default; Settings › Display & Home › Home screen picks another), **Apps**, and a voice key (the phone's
Assistant). The Cockpit, Editorial and Mosaic themes move these keys (see Themes below).
The status bar along the top shows the time, the date, the page's name and small icons for the USB, wireless,
Bluetooth and Wi-Fi links. A long press on the time opens Settings.

**Home** shows what to do next: the way to connect a phone (it says "Connect your phone" with none), or the next
turn from Android Auto; what is playing; and a small card each for Phone and Vehicle. It also shows one-time notes:
the result of an update, or safe mode.

**Apps** lists what this build has, in this order: Android Auto, Music, Phone, Vehicle, Drive, Map, Camera, Messages,
Emergency, Settings, Diagnostics. Phone appears only while a phone is connected or a phone could be paired. The
touchscreen, a knob or the steering keys all move around (see Controls below).

### Themes

A theme is a **layout** and a **colour scheme** (Settings › Display & Home › Theme); any colour scheme works with any
layout. The layouts:

- **Main**: rounded cards and the rail on the left (the default).
- **Race**: the same screens with cut corners and condensed type.
- **Cockpit**: Home as three round dials (what is playing, the next turn, the speed); the rail's keys in a round dock along
  the foot of every page.
- **Editorial**: Home in large type on thin lines; the rail's keys as text tabs under the status bar.
- **Mosaic**: Home as square tiles; the rail's keys as a column of tiles on the right.

The colour schemes: Amber (the default), Race, Glacier, Volt, Rosso, Ember, Aurora, Synthwave, Stealth, Heritage,
Daylight (light, for strong sun) and Ultraviolet. Race layout with the Race colours is the old Race theme; a unit set to
the Race theme before keeps it. While Android Auto shows inside the unit's frame, every layout uses the rail on the left.

Verified on hardware: yes (rail, Apps, Settings by category, two themes). The pinned slot, the Apps list with the 0.12
apps, the five layouts and the colour schemes: no.

## Android Auto

Open it with the rail's Auto key or Home's Android Auto card. The first time, the page offers two ways: **Wireless**
or **USB cable**, each with its steps.

- **Wired:** plug the phone into a USB port. Accept the phone's prompts (Android Auto, USB accessory).
- **Wireless:** pair the phone first (see Phone), with Settings › Phone & Android Auto › Wireless on. The unit makes its
  own Wi-Fi hotspot on 5 GHz for the phone. After pairing it reconnects by itself when the car starts. A change of
  the Wireless switch applies after a restart.
- **Layout** (Settings › Phone & Android Auto › Android Auto display › Layout; the phone fits it when it next connects):

| Setting | What you see |
|---|---|
| in the main UI | The projection in the page area, with the rail and status bar around it (the default) |
| full screen | The projection on the whole screen |
| split | The projection with a side strip on the right for OneAuto's widgets |
| strip | The projection with a thin info strip along the bottom |

- **After unplugging** (Settings › Phone & Android Auto › Wireless): *wait for Connect* (the default) keeps wireless quiet for the
  phone that was on the cable until you press Connect; *reconnect wirelessly* lets that phone come back over Wi-Fi at
  once.
- **Volume is the car's.** With Android Auto the phone sends its sound at a fixed level; the unit's volume (keys,
  knob, bottom bar) sets how loud it is. The phone's own volume keys do not.
- Settings › Phone & Android Auto › Android Auto display also has **Video** (auto, 480p, 720p or 1080p) and **DPI**; both apply on reconnect. Wireless Android Auto
  pauses while the unit uses Wi-Fi internet (see Network).

Verified on hardware: yes (wired, wireless, pairing, reconnect after reboot, cable takeover, the unplug setting, Full, Split and Strip).

## Phone

Rail › Phone (listed only when a phone is connected or can pair).

- **Pairing:** Settings › Phone & Android Auto › Phones › **Pair phone**, or the Phone page. The unit shows a code to compare with
  the phone: Confirm or Cancel. After a re-flash, remove OneAuto from the phone's Bluetooth list and pair again; old
  pairing data is never restored.
- **Paired phones** (the three newest are listed): each row shows its state (Android Auto · USB or wireless, Bluetooth
  connected, Not connected, or why a connect failed) and the buttons **Connect** (or Open), **Forget** (asks first),
  and **Music on / Music off**. **Hotspot password** (Settings › Connections › Hotspot) is new after Forget by default.
- **Calls:** an incoming call shows a panel over every screen, Android Auto and video included. Answer, hang up, mute;
  there is a **keypad** tab and a **recents** tab (missed, received, dialled, fetched from the phone when the page opens
  and never saved on the unit). Whether the phone lets the unit read its call history depends on the phone's
  permission for it. Calls never go through OneAuto's DSP.
- **Which device does what:** a phone with Android Auto projects, makes calls and can play Bluetooth music. A device
  without Android Auto (a tablet) is listed as calls only, or calls and music. A phone that is projecting
  Android Auto is kept off Bluetooth music. **Use for music** is per device and **off until you switch it on**: a newly
  paired phone plays its music on its own speaker until you press *Music on* on its row.
- **Bluetooth music** (0.12): a connected device streams over A2DP (SBC, or AAC where available), decoded in a
  separate locked-down process: if it ever fails, the song stops and the rest of the unit carries on. The Media screen
  has a Bluetooth tile and Now Playing shows its track; play, pause, next and previous go to the phone (AVRCP).
  **Volume is kept in step both ways:** the unit's volume goes to the phone, and the phone's volume keys move the
  unit's.
- One source plays at a time: the newest to start has the music (local, Android Auto, Bluetooth, radio).

Verified on hardware: pairing and calls yes; Bluetooth music no (the two A2DP endpoints register on the Pi, nothing more);
a second device and the volume sync no.

## Media

Rail › Media (Apps calls it Music). Home of Media lists **sources**: the card's own `ONEAUTO` drive (the music
partition, about 10.6 GiB on a 16 GB card) and USB drives (exFAT, FAT32, ext4, NTFS; Mac formats are not read),
all read-only. Copy music and video onto them from a computer.

- **Library:** Artists, Albums, Songs, Videos, Playlists, Folders. It fills in as a drive is read. **Search** is a
  field beside the title, with the on-screen keyboard.
- **Playlists:** save the queue as a playlist; play it back later.
- **Music:** MP3, AAC, FLAC, ALAC, WAV, AIFF, Ogg Vorbis, Opus, WMA, APE, AC-3, E-AC-3 and DTS; gapless; what was
  playing at power-off resumes at the next start.
- **Video:** H.264 and HEVC in hardware, other formats in software, subtitles and audio tracks. A touch on the picture
  shows the controls. A video too heavy for the Pi says so.
- **Radio** (0.12): the Radio tile needs an RTL-SDR stick. FM in stereo with the station name (RDS); AM, medium and
  shortwave bands; seek, scan, presets, station list; **Tools** for the spectrum, a calibration wizard and saving the
  gain; **Pause**, rewind and **record** the live programme (recordings share 24 MiB). The same stick also reads the
  tyre sensors, so a call or a tyre check can take it from the radio for a moment. Radio is the **receiver only**.
- Settings › Sound › **Music sources** shows the drives.
- A phone's own music over Bluetooth appears as a source too (see Phone).

Verified on hardware: local music, video, library, search and playlists yes; Radio no.

## Sound

Settings › Sound.

- **Volume** and **Output and microphone**. In the latter, the **output** and the **microphone** are two separate
  roles: each is *automatic* or a chosen sound card, and a choice holds across restarts and port changes.
- **Profile** (per chosen output card): **This unit's DAC** (bit-perfect where the card takes the music's rate) or
  **External DSP** (for an amplifier that does its own processing): the output is fixed at 48 kHz, OneAuto's DSP is
  forced off, and two limits apply: **Volume at start-up** (set at every start, never above the highest) and
  **Highest volume** (the volume stops there).
- **Sound processing** is OneAuto's own DSP, off by default; off keeps the output bit-perfect. On, the **Equaliser**
  (presets), **Speakers** (level, distance, high-pass, low-pass) and **Loudness** apply, and the output is no longer
  bit-perfect. With the External DSP profile these rows are dimmed and say why. Calls never go through the DSP.
- **Phone calls › Call clean-up** (on by default): removes the speakers' echo and steady noise (road, fan) from your voice
  during a Bluetooth call, with a short extra delay of about 10 ms. Switch it off if your voice sounds thin or choppy. Its
  settings are a first guess made without a car; they need tuning with a real car and phone.
- **Spoken directions › Voice prompts** (on by default) and **Voice volume**: the offline map's turn-by-turn prompts
  ("In 500 metres, turn left onto MG Road"), spoken in English with distances in your units (Settings › Display & Home ›
  Units) over the music, which quiets while they play. The volume is on top of the main volume. Off, nothing is loaded
  or started. Nothing speaks until the map's route guidance exists (a later release); this is the setting for it. The
  engine (espeak-ng) is a robotic voice; Hindi, Kannada, Tamil and Telugu data is in the image for later.
- The sound follows the USB DAC: unplug it and the sound moves to the next output (HDMI) with a note at the top.

Verified on hardware: DAC output, bit-perfect rates, DSP on and off yes; roles and the External DSP profile with the amplifier no.

## Vehicle and the Drive displays

**Vehicle** (rail's pinned key by default) shows an OBD-II adapter's values as tiles, the trip, trouble codes
(**Codes**), the **Log**, **Reset trip**, and a **Drive** key. Without an adapter it shows data marked **SIMULATED**.

**Drive** (Apps, or Vehicle's Drive key) has eight views: **Main** (rpm bar, gear and speed, six tiles including
the four tyres, the trip), **Touring**, **Engine** (only what this diesel reports, plus named analogue inputs and, from
0.12, Oil, Oil pressure and EGT when present), **Diagnostics** (codes; Clear needs a second press), **Track day**,
**Night**, **Sensors** and **Drag runs**. Swipe or use the strip's two keys to change view.

- **Drag runs (0.15):** times 0 to 100 km/h (0 to 60 mph when Settings › Units has mph) and the quarter mile (402 m).
  Press **Arm**, stop and stay still for a second, then go: timing starts when the car moves off. It reads the car's
  speed (OBD-II or CAN), else the GNSS's. A rolling start is not timed, a creep under 10 km/h re-arms it, and a lost or
  switched speed signal, a stop mid-run or a simulated speed (demo, simulated adapter) voids the run. Times show to
  0.01 s with the speed at the line; the last 50 runs are kept (the best times are never dropped) and the newest seven
  are listed. They are on Internal storage and are not exported. **Clear results** (under the list) forgets them all:
  press it twice, as with Clear codes (the second press within five seconds clears; the button says "Press again to clear").
- **What a tile shows:** a value that is current is bright. A value older than its own timeout is **dimmed** with its
  age (stale). A value never seen, or five timeouts old, is **absent**: its tile collapses or a substitute takes its
  place with the reason. An absent signal is never shown as zero.
- **Settings › Vehicle › Drive displays:** **Demo drive** (made-up data, to see the screens), alert levels for
  **coolant**, **battery** and **tyres**, **Test alert**, and a link to **Sensors**. A puncture alert takes the screen
  only after two low readings at least 30 seconds apart (one is a caution strip and the tile); acknowledged, it stays
  quiet for that tyre for ten minutes.
- Tyre units (bar, kPa, psi) are a setting; each tyre sensor must be paired by hand (Devices).
- The reverse view doesn't take the screen while the car is moving faster than 15 km/h (by the OBD-II adapter), and
  **Back** puts it away until reverse is next selected. See also Camera, below.

Verified on hardware: no (the Drive displays against real sensors, OBD-II with a real adapter, tyres: all open).

## Devices

Settings › Vehicle › **Devices** (also from the Drive Sensors view). One row per kind of device: OBD-II adapter,
Motion sensor, GNSS receiver, Temperature probes, Tyre sensors (RTL-SDR), Clock module, Ignition and power latch,
Reverse and lights inputs, Sound devices, Control knob or keypad, Analogue inputs (ADS1115), Reverse camera, Display
and touch, CAN interfaces, Sensor bus nodes, Canbox (steering keys, doors), Mesh radio (Meshtastic), HDMI display control.

- **Row states:** *Not fitted*; *Found, not added*; *Added, working*; *Added, no data*. The line under each row says why.
- **Detect hardware** probes each device in turn, by reads only (nothing is sent to the car). **Add all found** adds
  what it found and the summary says what needs one more step. Running it again never removes or resets anything.
- **Add** on a device's own panel is for the rest. The GPIO roles (Ignition and power latch, Reverse and lights) are
  never added automatically: watch the level change with the key, the gear lever or the lights, then press Add.
- Each device has a panel with live values, settings and calibration (tyre pairing, gear ratios the unit has learnt
  and proposes, the clock module, the canbox's frames, and so on). What is added starts by itself at every start,
  after the first frame. A device added but absent blocks nothing.
- **Reverse camera:** choose a USB camera or a composite-video capture stick (or a test pattern); mirror, flip and the
  guide lines' width and reach are set here. Reverse shows the camera by itself; Apps › Camera shows it by hand. The
  canbox's reverse shows it only after you switch that on in the canbox's panel.
- **CAN interfaces and the sensor bus:** every CAN interface listens only and never sends. To let OneAuto send on your
  own sensor bus (never the car's), put a file `oneauto-canbus.txt` holding one line, the interface wired to it (for
  example `can1`), on the card's boot partition from a computer; the screen can't do it (`docs/design/sensor-bus.md`). A sensor
  node's values reach the Drive tiles only once you pick their channel on its row.
- **Display and touch:** a panel's mode, and touch calibration (four crosses) if touches land in the wrong place.
  **Night brightness** there is a list of three choices, Off, By hours (night from one hour to another) or By sun (sunset to sunrise at the last position
  the GPS gave, kept across restarts, with today's two times shown in your 12 or 24 hour clock). Without a position, or
  where the sun does not set or rise that day, the hours are used (with By sun they are labelled Fallback night from and Fallback day from). A file from before 0.15.0 with the old clock switch on
  becomes By hours.
- **HDMI display control:** for an HDMI monitor that takes commands over its cable. Detect asks the monitor and says
  *Not supported*, *DDC/CI brightness*, *CEC power*, or both. Add it (it is never added by *Add all found*, because it
  changes what the screen does) and Night mode then dims the monitor itself over DDC/CI, at the brightness you set,
  instead of the black overlay. If the monitor stops answering or any command fails, OneAuto goes back to the software
  dim and does not try the monitor again for 10 minutes. The monitor is sent a new brightness only when it changes, and
  at most once a second. The switch **Turn the screen off with the ignition** (here, and in Settings › Display & Home ›
  Advanced; off by default) sends CEC standby, or the DDC/CI power mode where CEC is missing, when the ignition has been
  off for the whole grace period, just before OneAuto powers off or stays dimmed, and wakes the monitor again (CEC Image
  View On and Active Source) when the ignition returns. Many small HDMI touch screens do not support either: see the
  hardware guide. Not verified on a monitor: software only so far.

Verified on hardware: no.

## Map

Apps › Map. An offline moving map. Turn-by-turn navigation from the installed map packs is in the next section (0.18.0); Android Auto's own navigation stays the phone's.

- **Map files:** map packs (vector or raster) in a folder named `maps` at the top of a USB drive or Internal storage;
  `docs/user/offline-maps.md` says how to make one, and Settings > Connections > Maps lists what the unit found. With
  no file the page shows a grid and "No map file".
- It follows your position (needs a GNSS receiver) and can turn heading-up (the **N** key toggles north-up), with
  pan, pinch, **+**, **-**, **Follow**, an accuracy circle, a scale bar and the file's attribution.
- **Places:** save the current spot; one can be **Home**; the Places key walks them; tap a mark for its distance and
  bearing, Close, Home or Delete. Saved places hold at most 200 names of 40 characters.
- **Track:** a breadcrumb line of the drive. **GPX** writes it to a USB drive's `oneauto-tracks/` folder. In 0.12.0-pre1
  GPX says "Permission denied" until the maintainer's storage decision is made (CHANGELOG.md 1.8).
- **Layers:** Aircraft, Vessels, Mesh, Track. Aircraft and Vessels need the radio's `readsb` and `AIS-catcher`,
  which the image has since 0.15.0 (not yet tried on hardware), and an RTL-SDR with a suitable antenna. Mesh shows other nodes once the Messages page has
  been opened.

Verified on hardware: no.

## Navigate (offline, 0.18.0; stops and speed limits 0.19.0)

Turn-by-turn directions from the map packs on the unit, with no phone and no data. **Software-complete, not yet
tried on a real road: it has run only on the desktop simulator and in tests.** It needs a map pack with road data
(`route.oar`) and, to search by name, a place index (`search.oas`); `docs/user/offline-maps.md` shows how to make
them. A pack with only a map still shows the map, and you can still navigate to typed coordinates or a saved place
once a pack with roads covers both ends.

**Find a place.** On the Map page press **Navigate**. Type on the on-screen keyboard (a place, a street, or
coordinates such as `12.9716, 77.5946`) or press a category: Fuel, Charging, Parking, Food, Hospital, ATM. Each result
shows how far it is and in which direction, in your units. With nothing typed the page lists your saved places (Home
first) and the places you went to recently. A saved place also has **Go to** in its panel on the map.

**Preview.** Choosing a place shows the route on the map with its distance, time and arrival time, then **Start** or
**Cancel**. If no route can be made the card says why in plain words: no position yet (wait for the GNSS fix), no
installed map covers the area, the map has no road data, no road near you or the place, no route between them, or the
route helper is busy. Where a map pack is the cure a **Maps settings** button opens Settings > Maps.

**Several stops (0.19.0).** In the preview, **Add stop** opens the search again: the place you pick becomes the
destination and the one before it a stop on the way, up to five places in all. The card then reads "3 stops" with the
distance and time of the whole trip, and **Stops** opens the list in order (the last is the destination), each with a
**Remove** key. While guiding, the banner says "Stop 2 of 3" and the stop you are heading for; at a stop it shows a flag
and "Stop reached", names the next stop and carries on when you drive off (or after 15 seconds). **Skip stop** (bottom
right of the map) drops the next stop and routes to the one after it. Stops are driven in the order given; OneAuto does
not reorder them.

**Guidance.** The map follows you, heading up, with the route over it, the next turn marked and a banner across the top:
the turn, its distance, the street, "then ..." the step after, what remains and when you arrive, and **End**. Home's
card shows the same turn in every look (Main, Race, Cockpit, Editorial and Mosaic each lay it out their own way);
on other pages a strip over the status bar shows it, and touching the strip opens the map. If you leave the route the
banner says Recalculating and a new route is made from where you are (the helper may take a few seconds). **Arrived**
ends the route; **End** stops it at any time. Guidance keeps running while you use Media or any other page.

**Speed limit (0.19.0).** Where the map pack has the road's posted limit (packs built with 0.19.0 or later; many Indian
roads have none, and then nothing is shown), a round sign appears at the bottom left of the map while guiding, and on the
Drive page's Touring view beside the speed. It shows the number only, in your speed unit (Settings > Display & Home >
Units). Over the limit (by more than 3 km/h or 5 %) the sign turns the warning colour with a heavier ring. Settings >
Connections > Offline maps > **Speed limit alert** (off by default) also says the limit aloud once each time you go over.

**Voice.** Directions are spoken offline ("In 500 metres, turn left onto MG Road") in your distance units, over the
music (which ducks), once for each step. Settings > Sound > Spoken directions turns them off or sets the volume.
Nothing is spoken during a call, and nothing while Android Auto is guiding: **when Android Auto shows its own
navigation, OneAuto's banner and prompts step aside and come back after it ends.**

**From Home.** When an installed map pack has road data, Home's turn card also has a **Navigate** key (all five looks)
that opens the search; without such a pack Home reads as before ("Start a route on Android Auto"). If the packs on the
unit do not join up along your route, the preview says "The map packs do not connect here" with the **Maps settings**
button: see `docs/user/offline-maps.md` on building packs that overlap.

**Limits.** English prompts only. No lane guidance or live traffic. Names on the map (places, roads, points of interest)
are drawn for Latin script only, so a map with Kannada-only names shows none of those (the English name is used where the
map has one). A route can have up to five stops, driven in the order given. Roads are as good as the OpenStreetMap extract
and the car profile; one-ways and turn restrictions are used, but check the road in front of you. A pack that covers
only part of a trip cannot route across its edge. In the demo drive (Settings > Vehicle > Drive displays) the car
drives the route by itself, so the whole flow can be seen without a GNSS receiver.

Verified on hardware: no.

## Messages and SOS

Apps › Messages. Off-grid text over a LoRa mesh through a Meshtastic radio board on USB. **Read this first:** it
reaches only other mesh users within radio range and the nodes that relay for them. It does not call the police, an
ambulance or any control room. Carry a way to reach emergency services.

- Needs a supported board set to the **India (865-867 MHz)** region; the page's Radio row shows the board and region.
  Nothing transmits until a region is set. `docs/user/mesh.md` covers buying and setting up a board. With no board, the page
  runs a **SIMULATED** mesh.
- The channel is public: anyone in range with the same settings can read it.
- **Send:** the channel for everyone in range, or a node for a direct message; on-screen keyboard; **quick messages**
  ("I am safe", "Need help at my position", "On my way"). Each message shows sent, acknowledged or failed.
- **SOS:** press and confirm. The help message with your position goes out, then repeats every two minutes (at most 30)
  until you cancel. The page says plainly that it is on.
- **Position sharing** (Messages › Radio): off, on request, or every 15 minutes. It starts on request and is not saved.
- A new message shows in the alert strip and a count on the app.

Verified on hardware: no.

## Emergency

Apps › Emergency. A general-coverage **receiver** (narrow FM, AM, USB/LSB) for disaster and public broadcast, with
channel groups: Broadcast (All India Radio), Marine VHF (channel 16 first), Airband (121.5 MHz first), Amateur radio,
Weather (balloon carriers). Memories, a channel scan, recording and position are on the page.

- **Every group is off until you enable it.** Enabling asks you to confirm that you are responsible for holding any
  licence the law requires for receiving that service where you are. In India, the position for receiving anything
  beyond broadcast radio is yours to confirm before you enable a group.
- The radio only receives. Nothing here transmits.
- The channel lists are international (IARU Region 3); check the local band plan. HF needs a suitable antenna.

Verified on hardware: no.

## Network (Wi-Fi internet)

Settings › Connections › Wi-Fi internet › **Network**. Off by default: nothing connects anywhere until you switch **Wi-Fi
internet** on. Set the **Wi-Fi country** here too (it applies to the hotspot after a restart).

- The unit has one Wi-Fi radio, and the phone's hotspot and the internet link must share **one channel**. So only
  **5 GHz** networks are listed. **The router's channel wins:** the hotspot moves to a joined network's channel
  (between sessions; the phone's session ends and comes back).
- Rows say why a network is not joined: "Paused while wireless Android Auto runs"; "Can't be used while wireless
  Android Auto is on: choose a 5 GHz network"; "Its 5 GHz channel can't be shared ... (radar, or not allowed here): set
  the router to channel 36-48"; "6 GHz isn't supported"; "Restart to use this network". 802.1X and WEP are not supported.
- Radar (DFS) channels 52-144 cannot be joined while the hotspot runs. Use a channel 36-48 (or 149-165 where the country allows it).
- Pick a row to join, type the passphrase on the keyboard; a saved network offers Connect and Forget; hidden networks are
  added by name.

Verified on hardware: no (hotspot hand-over with the rebuilt Network page is open).

## Software update

Settings › System › **Software update** (or About › Check for update), which opens the **Software update** page. It shows what is installed
and "What's new".

- **Check** fetches the signed index from the update address (GitHub Releases; see `docs/dev/releasing.md`).
  Until the repository is public it says "Updates aren't published yet, or the update address is wrong". **Check when
  online** (a switch on the page) checks once per boot when the internet is reachable and only shows a line on Home.
- **Install from a file:** put an update file (`oneauto-<version>-<kind>.oaupd`) in the top folder of a USB drive or
  the card's `ONEAUTO` drive, then Check. It is found the same way.
- **Install** needs a tap, and **Restart to finish** needs a second tap. Both refuse while OBD-II reports the car moving
  ("Stop the car to install / restart"). The new version is written to the second system slot; the running system is
  not touched.
- **If an update fails:** an unhealthy start (no picture in 90 s, no healthy report in 90 s after that, any OneAuto
  restart) or a hang, crash, panic or power cut during the trial returns the unit to the old version by itself. Home and
  the update page then say so in words ("... didn't start properly, so OneAuto went back to ... Nothing was lost").
- An update never changes a **car** image into a **dev** image or back, and a car never installs an older or the same version.

Verified on hardware: yes (install, trial, confirm, and fall-back after a crash, a power cut and a hang), from a file. The
online check against GitHub: no.

## Controls

Settings › Vehicle › **Controls**: keys, remotes, knobs and the steering wheel's buttons. The page lists what each
key does.

- **Teach for: press / hold / double press** (switch it), then press the key to teach: the next key is learnt for that
  kind of press. A hold is 600 ms; a double press is two within 300 ms. A key with a taught double press waits about a
  third of a second before a single press acts.
- **Key test:** "press keys to see what each does". The last six keys are shown with their device and action, and do
  nothing else, so a steering key can be checked safely. It ends 15 s after the last key or when you touch a row.
- A canbox adds a "Canbox" device here. Its volume, track and call keys work at once; its arrows, OK, Back, Home and
  Menu do nothing until you teach them here (the canbox speaks through the CAN process, which OneAuto doesn't trust
  with the screen). It takes at most five presses a second, and its OK never confirms pairing, a software update,
  the licence notices or Detect and Add on Devices: use the screen or a knob there. A Pico knob is described in
  `hardware/knob-pico/` (untested).

Verified on hardware: no (keyboard and rotary keys were built in M3; the learning, holds and key test are 0.12).

## Settings

Settings opens on its home: five **quick toggles** along the top (Night mode, Wireless AA, Wi-Fi internet, Sound
processing, Bench mode; a tap changes each, and Night mode goes Auto, Day, Night in turn), and seven **group tiles**,
each with a line or two of what is set now. When an update has been found, a line above the toggles says so and opens
Software update. Tap a tile for its group: its sections down the left, one section's controls on the right. At
800×480 one shows at a time: the sections, then a section's controls, with **Back** up a level each time.

| Group | Sections and their controls |
|---|---|
| Display & Home | **Brightness & night**: Night mode (Auto, Day, Night), brightness by day and by night · **Theme**: layout and colour scheme (see Themes) · **Screen**: pinned app, display mode (asks "Keep this display mode?" for 10 s), touch calibration · **Units** and **More units**: see Units below · **Advanced**: backlight (software dim or PWM on GPIO 18) |
| Sound | **Volume**: volume, the External DSP's start-up and highest volume · **Output and microphone**: output card, microphone card, External DSP profile · **Sound processing**: on or off, Equaliser, Speakers, Loudness · **Music sources** · **Phone calls**: call clean-up on or off · **Spoken directions**: voice prompts on or off, voice volume |
| Phone & Android Auto | **Phones**: Pair phone, and a card for each paired phone (Connect or Open, Music on or off, Forget) · **Wireless**: wireless Android Auto, after unplugging · **Android Auto display**: video quality, text size (DPI), layout |
| Connections | **Wi-Fi internet**: on or off, Network, Wi-Fi country · **Hotspot**: when its password changes · **Mesh radio**: share my position, Messages |
| Vehicle | **Devices and sensors**: Devices, sensors and tyres · **Controls** · **Drive displays**: demo drive, test alert · **Drive alerts**: coolant, battery and tyre levels · **Reverse camera** |
| Power | **After the ignition**: grace period, the delay from ignition off to shutdown (0:00, 0:30, 1:00, 2:00, 5:00, 15:00 or 30:00; see [ignition-wiring.md](ignition-wiring.md)), then power off or stay on dimmed (low voltage always powers off), bench mode (resets at boot) · **Restart or power off**, and the optional **Power button** (a wired momentary switch: tap for screen off or on, hold 2 s to power off; see [power-button-wiring.md](power-button-wiring.md)) |
| System | **Software update** · **Date and time**: time zone, clock (12 or 24 hour), date order · **Performance**: off or dedicated core · **Diagnostics** · **About**: About, save a support bundle |

The controls: a **switch** for on or off; **segments** for two or three choices; a **slider** with − and + for a number
(tap either side of the knob for a step); **chips** for the grace period; and for a longer list (video quality, layout,
DPI, time zone, output and microphone card, pinned app, display mode, backlight, hotspot password, Wi-Fi country) a
**sheet** with every choice, the one now ticked; a tap picks one and closes it. **Night mode Auto** follows the lights
input once one is added under Devices, and stays Day without one. **Restart** and **Power off** ask on a sheet first:
Cancel, or the red button.

With a knob or keys: turn or the arrows move between the toggles and tiles, the sections and the controls; push on a
tile or a section to open it. Push on a switch or a two-way choice to change it; push on a slider, a three-way choice,
the chips or the theme to hold it, turn to change it, push again to let go; push on a sheet's row to open the sheet.
Back closes a sheet, then goes up a level, then out of Settings.

The status bar's time shows "?" until a phone, the network, an RTC or you have set the clock. **Diagnostics** shows boot
times, temperature, throttling, links and the log's tail. **About** shows version, build, image kind and slot, kernel,
board, storage, uptime, **Check for update** and **Save a support bundle**.

### Performance

Settings › System › **Performance**: *Off* (the default) leaves every thread where the scheduler puts it. *Dedicated
core* keeps the Pi's last core (core 3) for the video decode and pacing threads and the audio mixer, and moves the rest of
OneAuto's threads to cores 0 to 2. It takes effect at once, with no restart, and is undone the same way; nothing in the
image's boot line changes. Threads are told apart by name, and a thread started later (a new video stream's decoder) is
placed within two seconds. With fewer than four cores the last core is the dedicated one; with one core nothing is
separated. To see whether it helps, look at the log's once-a-minute video line, which ends with the setting: "video: shown
… late … drops … , performance dedicated": compare *late* and *drops* with it off and on over the same drive. Not tried on
a Pi yet: whether it helps is for the owner to measure. A fan that comes on by temperature is a wiring job:
[fan-wiring.md](fan-wiring.md).

### Units

Settings › Display & Home › **Units** chooses the unit of every value OneAuto shows. A segmented **Metric / UK / US**
preset sets them all at once, with a live preview line under it ("62 km/h · 24 °C · 2.2 bar · 12:54 PM"); under it
(and in **More units**) each unit has its own row and sheet. Picking one unit yourself makes the preset **Custom**.

| Setting | Choices |
|---|---|
| Speed | km/h, mph |
| Distance | km, mi (short distances in m, or ft) |
| Temperature | °C, °F |
| Pressure | bar, psi, kPa |
| Fuel economy | L/100 km, km/L, MPG (US), MPG (UK) |
| Clock (Date and time) | 12 hour, 24 hour |
| Date (Date and time) | day then month, month then day |
| Altitude | m, ft |
| Coordinates | decimal degrees, degrees-minutes-seconds |

The presets: **Metric** is km/h, km, °C, bar, L/100 km, m, day-month, and the clock the layout has always had (24 hour
in Race, else 12 hour). **UK** is mph, mi, °C, psi, MPG (UK), 12 hour, day-month. **US** is mph, mi, °F, psi, MPG (US),
12 hour, month-day, ft.

What changes: the Drive pages and their gauges, the Vehicle page, the Devices pages, the Map (speed, scale bar, altitude,
coordinates, and the distance to a place or a radio target), the next turn from the phone when it sends metres, the
status bar's clock and date, the mesh nodes' distances, the alerts' texts, the Diagnostics temperature, and the Drive
alert levels in Settings, which you step in the unit shown. **What stays**: battery volts, percentages, radio
frequencies, g-force, angles, lap times and storage sizes. The levels, the saved settings, the logs and the CAN and OBD
data are always stored in metric, so changing units never changes what an alert means. **Android Auto's own picture** (its
map, its speed and distances) uses the phone's units, set in Android Auto on the phone, not here.

An earlier tyre-pressure choice (Devices › Tyre sensors) is now this Pressure setting, and the clock still follows the
layout until you choose 12 or 24 hour, so nothing changes on a car until you choose.

Verified on hardware: yes (the earlier Settings by category). This Settings, its groups and controls: no.

## When something goes wrong

| What | What to do |
|---|---|
| A page misbehaves | Settings › Power › **Restart** (then Restart on the question). Android Auto reconnects. |
| It keeps crashing | After 3 crashes in 10 minutes OneAuto starts in **safe mode**: wireless and resume are off, and Home says so. Switch the car off and on (a power cycle) to leave it. |
| You need to report a problem | Settings › System › About › **Save a support bundle**. A text file lands on the card's boot partition in `ONEAUTO-SUPPORT/` (read it on a computer). It has no network or phone names, no addresses, no positions. Take a note of what was on screen. |
| You need the detailed log | On a computer, make an empty file named exactly `oneauto-debug` on the card's boot partition (the small FAT volume), put the card back and use the unit. `ONEAUTO-LOG/` then gets a numbered folder per boot (`oneauto.log`, `gst.log`, `dmesg.txt`, `boot.txt`). **Delete the file and never drive with it on:** the boot partition is written every 10 s and a power cut can damage it. |
| A reverse camera does nothing | Devices › Reverse camera; "No picture: ..." says why. |
| Updates failed | See Software update; the unit has already gone back. |
| Nothing at all | Re-flash (`docs/dev/build-and-flash.md`). The `ONEAUTO` music drive survives a re-flash from a Mac; settings and pairings do not. |

The first start of a car image has its own check list: `docs/user/first-run-checklist.md`.

Verified on hardware: Restart, safe mode and the watchdog yes; the support bundle and the debug flag's use in 0.12 no (not recorded).
