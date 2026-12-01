# OneAuto control knob: a Raspberry Pi Pico as a standard USB keyboard plus media keys (CircuitPython 9).
# UNTESTED on hardware: see README.md. Two rotary encoders with push, five keys; every control is a plain key
# OneAuto already knows, so it works when plugged in (and Settings > Vehicle > Controls can teach it others).
import time

import board
import keypad
import rotaryio
import supervisor
import usb_hid
from adafruit_hid.consumer_control import ConsumerControl
from adafruit_hid.consumer_control_code import ConsumerControlCode as CC
from adafruit_hid.keyboard import Keyboard
from adafruit_hid.keycode import Keycode

# f-install review: in the car the Pico is powered with the hub, seconds before the Pi's USB host enumerates it, and
# adafruit_hid's constructors raise OSError when the host isn't there after one retry: code.py then stops for good.
# So wait for the host first, and keep going through a host that goes away (the Pi rebooting) instead of crashing.
while not supervisor.runtime.usb_connected:
    time.sleep(0.1)
kbd = Keyboard(usb_hid.devices)
media = ConsumerControl(usb_hid.devices)


def safe(f, *args):
    """A HID report; a host that isn't listening (suspended, rebooting) drops it rather than stopping the loop."""
    try:
        f(*args)
    except OSError:
        pass


# Encoder 1 moves the focus (clockwise: down), encoder 2 is the volume. Swap an encoder's A and B wires (or the two
# pins here) if it turns the wrong way.
nav = rotaryio.IncrementalEncoder(board.GP2, board.GP3)
vol = rotaryio.IncrementalEncoder(board.GP6, board.GP7)

# Each button: its pin (to GND when pressed), and what it sends: a keyboard key (held as long as the button, so
# OneAuto's long press on Select works) or a media key (sent once).
BUTTONS = (
    (board.GP4, "key", Keycode.ENTER),  # encoder 1's push: Select
    (board.GP8, "media", CC.PLAY_PAUSE),  # encoder 2's push
    (board.GP10, "key", Keycode.LEFT_ARROW),
    (board.GP11, "key", Keycode.RIGHT_ARROW),
    (board.GP12, "key", Keycode.ESCAPE),  # Back
    (board.GP13, "key", Keycode.HOME),
    (board.GP14, "media", CC.MUTE),
)
keys = keypad.Keys(tuple(b[0] for b in BUTTONS), value_when_pressed=False, pull=True)
last_nav, last_vol = nav.position, vol.position

while True:
    event = keys.events.get()
    if event:
        _, kind, code = BUTTONS[event.key_number]
        if kind == "key":
            if event.pressed:
                safe(kbd.press, code)
            else:
                safe(kbd.release, code)
        elif event.pressed:
            safe(media.send, code)
    p = nav.position
    if p != last_nav:
        step = Keycode.DOWN_ARROW if p > last_nav else Keycode.UP_ARROW
        for _ in range(min(abs(p - last_nav), 8)):
            safe(kbd.send, step)
        last_nav = p
    p = vol.position
    if p != last_vol:
        step = CC.VOLUME_INCREMENT if p > last_vol else CC.VOLUME_DECREMENT
        for _ in range(min(abs(p - last_vol), 8)):
            safe(media.send, step)
        last_vol = p
