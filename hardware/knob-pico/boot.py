# OneAuto control knob: in the car the Pico is only a keyboard. Its CIRCUITPY drive and serial console stay off unless
# Back (GP12) is held while it is plugged in, so OneAuto never sees a USB drive appear. UNTESTED (README.md).
import board
import digitalio
import storage
import usb_cdc

back = digitalio.DigitalInOut(board.GP12)
back.switch_to_input(pull=digitalio.Pull.UP)
if back.value:  # not held: high through the pull-up
    storage.disable_usb_drive()
    usb_cdc.disable()
