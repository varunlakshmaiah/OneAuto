# Example, not a real vehicle: a climate profile for OneAuto's invented HVAC unit (climate.dbc). Copy it, and the DBC it
# names, beside your own car's DBC in dbc/ on the data partition, and change the names to your car's.
#
# profile <name>                the name the Climate page shows
# example                       marks a profile that is not a real vehicle (the page says so)
# show <role> <Message>.<Signal> [factor]
#                               what to read: the DBC signal bound to a role (the usual DBC mapping applies);
#                               roles: temp (set temperature, degrees C), fan (speed step), mode (air distribution
#                               0 face, 1 face and feet, 2 feet, 3 feet and screen, 4 screen), ac, recirc, defrost (rear, 0 or 1)
# send <role> <Message>.<Signal> <min> <max> <step>
#                               optional: the DBC signal a change is written to, and its range. Frames are sent only on
#                               an interface set to the "bus" role, never on the car's own (listen-only) bus, and carry
#                               this signal plus, for the other send signals of the same message, the values the unit last
#                               showed (a command message carries the whole state; none is sent until each was seen). No counters
#                               or checksums.
profile Example climate unit (example, not a real vehicle)
example
show temp CLIMATE_STATE.SetTemp
show fan CLIMATE_STATE.FanSpeed
show mode CLIMATE_STATE.Mode
show ac CLIMATE_STATE.AcOn
show recirc CLIMATE_STATE.Recirc
show defrost CLIMATE_STATE.RearDefrost
send temp CLIMATE_CMD.SetTemp 16 30 0.5
send fan CLIMATE_CMD.FanSpeed 0 8 1
send mode CLIMATE_CMD.Mode 0 4 1
send ac CLIMATE_CMD.AcOn 0 1 1
send recirc CLIMATE_CMD.Recirc 0 1 1
send defrost CLIMATE_CMD.RearDefrost 0 1 1
