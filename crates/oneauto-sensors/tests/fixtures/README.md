# oneauto-sensors test fixtures

| File | How it was made |
|---|---|
| `neo-m8n.nmea` | Synthetic. Written by `python3 make-nmea.py > neo-m8n.nmea`: seven u-blox NEO-M8N style sentences (TXT, RMC, GGA, GSA, VTG) for two seconds of a made-up track near 1° N 1° E. It is not a recording. |
| `rtl_433.jsonl` | Hand-written lines in the JSON format of `rtl_433 -F json`; the sensor IDs and values are invented. |
