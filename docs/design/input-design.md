# Driving OneAuto without the touchscreen

Written 2026-11-30 on branch `fx-input` for the maintainer's O-14 ("a 4-way navigation so that we can use any input
devices later ... physical buttons as an alternative to the touchscreen while driving") and O-15 (the full set of media
keys). This note is the research, the rules OneAuto follows, and the input devices to fit. The code is in
`crates/oneauto/src/input/` (keys, devices, routing) and `crates/oneauto/src/ui/focus.rs` (where the focus goes).

## 1. What production systems and the standards do

### Rotary controllers: turn, push, nudge, and a few hard keys

Every carmaker that dropped the touchscreen as the only input converged on the same controller: a knob that **turns**
(fine steps through a list), **pushes** (select), and **tilts or nudges** in four (sometimes eight) directions (coarse
moves between areas of the screen), surrounded by a handful of fixed keys (Back, Home or Menu, and shortcuts).

- **BMW iDrive.** The maintainer's manuals list the Controller's operations as turn, press, and move (tilt) in four
  directions, with MENU, BACK and shortcut buttons beside it; tilting left closes the current screen and shows the
  previous one, and BACK reopens the previous screen ([BMW X1 manual, ManualsLib](https://www.manualslib.com/manual/1294314/Bmw-X1.html?page=18),
  [BMW 2 Series manual](https://www.manualslib.com/manual/979414/Bmw-2-Series.html?page=23)). Some models tilt in two
  directions only.
- **Mazda Connect.** The commander knob is turned or tilted to move the cursor and pressed to select; Back returns to
  the previous screen; a Home button shows the home screen; long-pressing Favourites stores the current item
  ([Mazda owner's manual, "Commander Switch Operation"](https://owners-manual.mazda.com/gen/en/mzdconnect/gen_mzdconnect_en_v1/contents/32020200.html)).
  Mazda uses one long press, for one meaning, on one key.
- **Audi MMI and Mercedes COMAND** follow the same rotary-push-nudge-plus-hard-keys pattern; I did not open their
  manuals for this note, so nothing below depends on their details.

### Android Automotive OS (AAOS): the reference model for focus

Google's rotary documentation for AAOS is the most complete public specification of knob-and-D-pad behaviour
([Rotary controller](https://source.android.com/docs/automotive/hmi/rotary_controller),
[Develop apps](https://source.android.com/docs/automotive/hmi/rotary_controller/app_developers)):

- **Nudge is coarse, rotation is fine.** "Nudging is used for coarse navigation in the user interface"; the screen is
  divided into `FocusArea`s and "nudging navigates between these FocusAreas". "Rotation navigates through the focusable
  views in a FocusArea in the same order as the Tab key."
- **The nudge target is found geometrically**: explicit attributes exist only "when the geometric search used by
  default doesn't find the desired target". Within the target area, a default focus, else focus history (nudge right,
  then left, comes back to where you were).
- **No wrap by default.** Rotation stops at the ends; "to enable rotation to wrap around in this FocusArea,
  `app:wrapAround` can be set to true".
- **Center and Back.** Center (keycode 23, `KEYCODE_DPAD_CENTER`) "takes action on the focused view"; Back (4) works as
  usual everywhere. Nudges arrive as D-pad up, down, left and right.
- **Touch mode.** "When the user touches the screen, the focus highlight disappears." After a touch, the first nudge,
  rotation or Center press only brings the highlight back: it "starts rotary mode by focusing a view, but is typically
  ignored."
- **Direct manipulation.** A slider (`SeekBar`) is entered with Center; rotation then adjusts it instead of moving
  focus, and Back leaves. Lists scroll so the newly focused row is visible.

Android's own D-pad search (`FocusFinder`, used by Android TV and AAOS for the arrow keys) picks, among the views past
the current one's edge in the pressed direction, those overlapping it across the direction ("in the beam") first, then
the smallest `13 × along² + across²` ([FocusFinder.java](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/core/java/android/view/FocusFinder.java)).
OneAuto uses the same rule (`focus::nearest`), so the behaviour is the one Android users know.

### Android Auto (projection): what the head unit sends

Android Auto's head-unit protocol isn't public; our protocol notes come from LIVI and aasdk (docs/protocol/input-audio-and-focus.md 5.5).
The head unit lists the keycodes it may send in discovery, sends key reports (down, then up), and sends a rotary turn
as a relative event with keycode 65536 and a delta of ±1. LIVI's choices: the knob's press is 23, Back 4, Home 3, the
D-pad 19–22, the Assistant 84, play/pause 85, next 87, previous 88. Android Auto has no published way for the head
unit to know where the phone's focus is, nor to hand focus back and forth.

### Apple CarPlay

CarPlay supports a knob or touchpad with a focus highlight, and in a windowed layout (CarPlay beside the car's own UI)
it supports **focus transfer**: "The driver can simply nudge the knob to transfer focus", and "only one focus highlight
is shown at a time by arbitrating focus between CarPlay and your system"; when focus goes to CarPlay the system passes
"heading and position information" so CarPlay highlights "the most intuitive UI element"
([WWDC23, "What's new in CarPlay"/session 10150](https://developer.apple.com/videos/play/wwdc2023/10150/)).

### Driver distraction

NHTSA's Visual-Manual Driver Distraction Guidelines (78 FR 24817, April 2013) accept a task for use while driving
when, for at least 21 of 24 test drivers, no more than 15% of glances away from the road last longer than 2.0 s, the
mean glance is at most 2.0 s, and the total eyes-off-road time is at most 12.0 s; and they state that the driver should
keep at least one hand on the wheel, that any task should be interruptible at any time, and that the driver should
control the interface, not the reverse ([Federal Register](https://www.govinfo.gov/link/fr/78/24861)). For a key-driven
UI this means: a press must have a predictable result, so the driver needn't look to see where the focus went; a task
must survive being left half-way (the focus stays where it was); and long sequences are a design smell.
ISO 15008 (legibility of in-vehicle displays) is behind a paywall; what it bears on here is that the focus highlight
must be seen at a glance: OneAuto's is a 3 px outline (at 480 lines; scaled with the screen) in the accent colour.

## 2. The rules OneAuto follows

1. **Focus is always visible and never lost.** After a key, a control is always outlined. If it leaves the screen (a
   page opens, a panel closes, a list changes), the focus goes to the page's first control (`Ui::keep_focus`).
   Touch hides the outline (AAOS's touch mode); the first key after a touch only shows it again, where it was if that
   control is still there, else on the page's first control.
2. **The arrows go by place.** Up, Down, Left and Right go to the nearest control in that direction, by FocusFinder's
   rule, computed from where each control is drawn (section 4). Where nothing lies in that direction the focus stays:
   **no wrap** on any page (AAOS's default; a wrap jumps the focus where the driver isn't looking).
3. **A turn goes by reading order.** A rotary turn (Next, Previous) goes through the page's controls, then its list,
   then the rail, then the bottom bar; it stops at both ends.
4. **Lists scroll with the focus.** Up and Down inside a list go row by row, the list scrolling to keep the row in view;
   past its first or last row they leave the list by place.
5. **Values are held, then changed** (AAOS's direct manipulation). A slider, a number in Settings (volume, brightness,
   DPI, grace period), a choice of more than two (display mode, time zone, Android Auto layout) and the seek bar are
   pushed (Select) to hold them; the arrows and a turn then change the value (up, right and clockwise more); Select
   lets go; Back lets go too, and puts a slider back where it was. Unheld, the arrows move past them like any control,
   so moving through Settings never changes a setting by accident. An on/off or a two-way choice (day/night, theme)
   steps at each Select, as before.
6. **One Back.** Back is one step up everywhere: it closes the on-screen keyboard or a panel, takes a setting's row up to
   its category, walks the library back through its own places, otherwise is the page's Back button. On Home it does
   nothing. Over the projection it gives the knob back to the phone.
7. **One Home.** Home is OneAuto's Home from every screen, the projection included.
8. **One long press.** Holding Select for 0.6 s is **Back** (the default) or **Home** (Settings › Vehicle › Controls).
   Back is the default: it is the more frequent need, reversible, and the only way up on a 5-way joystick that has
   no Back key, while Home is always one move away on the rail. It acts once, at 0.6 s, without waiting for the
   release; the press that started it does not select. A long press never repeats.
9. **Held keys repeat at our pace, not the device's.** A held arrow or turn key moves once, then after 0.5 s every
   0.15 s (6.7 a second): fast enough to cross a list, slow enough to stop where meant. The volume keys repeat the same
   way. Nothing else repeats. The kernel's own autorepeat is ignored: its rate differs between devices, and some
   remotes have none.
10. **Nothing needs a pointer.** Every control of every page, in both themes, is reachable with the arrows alone and with
   a turn alone, and none is a trap (tests: `focus_moves_on_every_page`).
11. **The projection's knob.** While the phone projects, the arrows, Select and Back are the phone's (keycodes 19–23 and
   4) and a turn is the phone's rotary (relative 65536, ±1). Menu gives the shell around the projection the knob (the
   rail, or the side in Split and Strip); from the shell, an arrow toward the projection with no control left that way
   gives the knob back to the phone (CarPlay's nudge transfer), and so does Back; Menu again goes Home. Android Auto
   offers no focus hand-over, so the way from the phone to the shell stays a key: Menu.

## 3. Input devices for the maintainer's car

| Device | Gives | Fits OneAuto? | Notes |
|---|---|---|---|
| **5-way joystick or D-pad** (4 directions + press), USB HID or on GPIO | Up, Down, Left, Right, Select | **Yes, fully.** Long-press Select = Back | Cheapest and most robust; one hand, no looking: each direction is felt. Add two keys for Back and Home if there is room. |
| **Rotary encoder with push** (e.g. a KY-040 on GPIO, or a USB "media knob") | Next, Previous, Select | **Yes.** Every control by turning; values held by a push | No directions, so moves are linear: long pages take many detents. Needs a Back key, or long-press Select = Back. |
| **Knob with nudge** (turn + push + 4-way tilt, as iDrive) | All of the above | **Best**, if one can be had | Turn for lists, nudge for areas: the production answer. Rare as a hobby part; some CAN-bus retrofit knobs exist. |
| **The steering wheel's audio buttons** | Usually volume ±, next/previous, mode, phone | Media and call keys only | Needs an adapter that reads the wheel (resistor ladder or CAN) and presents a USB keyboard; then each button is learnt in Settings › Controls. Too few buttons to navigate menus alone. |
| **USB or Bluetooth remote** (TV-style, air-mouse) | Arrows, OK, Back, Home, Menu, media, volume | Yes, fully | Good on the bench; in the car, it slides about. The TV's CEC remote over HDMI already works this way. |
| **Small keyboard** | Everything | Yes | For the bench; not for driving. |

**Recommendation.**
1. **A 5-way joystick module with two extra keys (Back, Home), mounted where the hand rests** (centre console or a
   steering-column bracket), as a USB HID device (a Pro Micro or similar presenting a keyboard), or on the Pi's GPIO
   with the kernel's `gpio-keys` driver. Every action is a different place under the thumb, which is what the glance
   limits ask for.
2. **Or a rotary encoder with push plus a Back key**, for a knob-shaped control. Add the 5-way's nudges later if the
   knob has them.
In both cases, an adapter for the steering wheel's audio buttons for the media and call keys (O-15).

**Mappings.**

| Action | Keyboard | Remote / CEC | 5-way + 2 keys | Rotary + push + Back | Wheel adapter (learnt) |
|---|---|---|---|---|---|
| Up, Down, Left, Right | arrow keys | arrows | the four directions | (none) | (none) |
| Next, Previous | (none) | (none) | (none) | turn clockwise, anticlockwise | (none) |
| Select | Enter | OK, Select | press | push | (none) |
| Back | Escape, Backspace | Back, Exit | Back key, or hold press 0.6 s | Back key, or hold push 0.6 s | (none) |
| Home | Home | Home | Home key | hold push (if set to Home) | (none) |
| Menu (the shell's knob over the projection) | F2, Menu | Menu | (learn one) | (learn one) | Mode |
| Media and volume | media keys | media keys | (none) | (none) | each button learnt |
| Answer, Hang up, Voice | (none) | Phone keys | (none) | (none) | each button learnt |

A rotary encoder on GPIO arrives as a relative axis (the kernel's `rotary-encoder` driver with
`rotary-encoder,relative-axis`); OneAuto takes any device that has a turning axis and no mouse button as a knob, one
step per detent. GPIO drivers and overlays are an image change, not in this branch.

## 4. How the focus finds the controls

`ui/focus.rs` doesn't copy any page's layout into Rust. Each control of the screen's line is focused in turn (Slint
properties only: nothing is drawn), and the item tree is walked for borders as wide as the focus outline that weren't
there with nothing focused; their union is the control's place. FocusFinder's rule then picks the target. A list
draws only its rows in view, so only rows near the focused one (or the last one focused) are looked for; a list
scrolled away by touch stands for its last focused row (it scrolls back to it). The walk reads Slint's item tree
through its `private_unstable_api` (what Slint's own testing backend does), pinned to Slint 1.19.1 by Cargo.lock: a
Slint upgrade that breaks it fails to compile, and `focus_moves_on_every_page` catches one that compiles but finds
nothing. Any new page gets four-way focus without code, as long as its controls draw the theme's focus outline
(`Theme.focus-w`).

## 5. Media keys (O-15)

| Key (Linux name) | Action | Goes to |
|---|---|---|
| PLAYPAUSE | Play/pause | the music's owner: local music or video if it owns, else the phone (85) |
| PLAY, PLAYCD | Play | owner (local Play, phone 126) |
| PAUSE, PAUSECD | Pause | owner (local Pause, phone 127) |
| STOPCD, STOP | Stop | owner (local Stop, phone 86) |
| NEXTSONG, PREVIOUSSONG | Next, Previous | owner (phone 87, 88) |
| FASTFORWARD, REWIND | Fast forward, Rewind | owner (local ±10 s, phone 90, 89) |
| VOLUMEUP, VOLUMEDOWN | Volume ±5 | OneAuto's mixer, always; a volume key unmutes |
| MUTE | Mute on/off | OneAuto's mixer, always |
| PICKUP_PHONE, PHONE | Answer | the call: answers one ringing |
| HANGUP_PHONE | Hang up | the call: rejects one ringing, ends one running |
| VOICECOMMAND, ASSISTANT, SEARCH | Voice | the phone's Assistant (84), on any screen |

The transport keys act at their press, on every screen (not only over the projection: Home's card drives the phone's
music too). With nothing owning the music and no phone to take the key, they go to the local player, so Play resumes
it. The phone's keys 86, 89, 90, 126 and 127 are now offered in discovery. Any key can be learnt for any action, per
device, in Settings › Vehicle › Controls.
