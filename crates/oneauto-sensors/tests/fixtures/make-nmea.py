#!/usr/bin/env python3
"""Writes neo-m8n.nmea: a synthetic two-second u-blox NEO-M8N style track near 1 deg N 1 deg E (a made-up spot in
the Gulf of Guinea), 2026-12-01 10:15:41-42 UTC. Usage: python3 make-nmea.py > neo-m8n.nmea"""
from functools import reduce

def s(body):
    return f"${body}*{reduce(lambda a, c: a ^ ord(c), body, 0):02X}"

for line in [
    "GNTXT,01,01,02,u-blox AG - www.u-blox.com",
    "GNRMC,101541.00,A,0100.38190,N,00100.15700,E,41.2,87.5,011226,,,A",
    "GNGGA,101541.00,0100.38190,N,00100.15700,E,1,08,1.0,912.2,M,-86.3,M,,",
    "GNGSA,A,3,05,13,15,18,20,24,29,30,,,,,1.8,0.9,1.5",
    "GNRMC,101542.00,A,0100.38196,N,00100.15800,E,41.3,87.6,011226,,,A",
    "GNVTG,87.6,T,,M,41.3,N,76.5,K,A",
    "GNGGA,101542.00,0100.38196,N,00100.15800,E,1,09,0.9,912.4,M,-86.3,M,,",
]:
    print(s(line))
