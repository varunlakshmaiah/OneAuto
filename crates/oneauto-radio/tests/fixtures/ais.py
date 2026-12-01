# Builds tests/fixtures/ais.nmea by hand, independently of crate::targets: AIS messages as bit fields (ITU-R M.1371),
# armoured six bits a character, in !AIVDM sentences with their NMEA checksums.
def u(v, n):
    return format(v & ((1 << n) - 1), '0%db' % n)
def s6(text, n):
    out = ''
    for ch in text.ljust(n, '@')[:n]:
        c = ord(ch)
        out += u(c - 64 if c >= 64 else c, 6)
    return out
def armour(bits):
    fill = -len(bits) % 6
    bits += '0' * fill
    out = ''
    for i in range(0, len(bits), 6):
        v = int(bits[i:i+6], 2)
        out += chr(v + 48 if v < 40 else v + 56)
    return out, fill
def sentence(parts, i, n, seq, payload, fill):
    body = 'AIVDM,%d,%d,%s,A,%s,%d' % (n, i, seq, payload, fill)
    x = 0
    for b in body.encode():
        x ^= b
    return '!%s*%02X' % (body, x)
lines = []
# Type 1: MMSI 419000123 at 9.96667 N, 76.24167 E, 12.3 kn, course 87.5.
b = u(1, 6) + u(0, 2) + u(419000123, 30) + u(0, 4) + u(0, 8) + u(123, 10) + u(1, 1) + u(int(76.24167 * 600000), 28) + u(int(9.96667 * 600000), 27) + u(875, 12) + u(511, 9) + u(30, 6) + u(0, 2) + u(0, 3) + u(0, 1) + u(0, 19)
p, f = armour(b); lines.append(sentence(1, 1, 1, '', p, 0))
# Type 5 in two parts: the same ship's name.
b = u(5, 6) + u(0, 2) + u(419000123, 30) + u(0, 2) + u(0, 30) + s6('VT1234', 7) + s6('SAGAR DEEP', 20) + u(70, 8) + u(0, 30) + u(0, 4) + u(0, 20) + u(0, 8) + s6('KOCHI', 20) + u(0, 1) + u(0, 1)
p, f = armour(b)
lines.append(sentence(2, 1, 2, '3', p[:60], 0)); lines.append(sentence(2, 2, 2, '3', p[60:], f))
# The type 1 again (now named), and a class B (type 18): MMSI 419000456 at 10.5 N, 75.75 E, 6.0 kn, course 180.0.
b = u(1, 6) + u(0, 2) + u(419000123, 30) + u(0, 4) + u(0, 8) + u(124, 10) + u(1, 1) + u(int(76.24 * 600000), 28) + u(int(9.97 * 600000), 27) + u(880, 12) + u(511, 9) + u(31, 6) + u(0, 2) + u(0, 3) + u(0, 1) + u(0, 19)
p, f = armour(b); lines.append(sentence(1, 1, 1, '', p, 0))
b = u(18, 6) + u(0, 2) + u(419000456, 30) + u(0, 8) + u(60, 10) + u(1, 1) + u(int(75.75 * 600000), 28) + u(int(10.5 * 600000), 27) + u(1800, 12) + u(511, 9) + u(0, 6) + u(0, 2) + u(0, 8) + u(0, 20)
p, f = armour(b); lines.append(sentence(1, 1, 1, '', p, 0))
# A corrupted checksum and an unknown type: ignored.
lines.append(lines[0][:-2] + '00')
print('\n'.join(lines))
