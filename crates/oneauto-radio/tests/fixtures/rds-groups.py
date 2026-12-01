# Builds an RDS data-bit fixture by hand, independently of the Rust encoder: g(x) = x^10+x^8+x^7+x^5+x^4+x^3+1,
# checkword = (m(x) x^10 mod g(x)) XOR offset; A=0x0FC B=0x198 C=0x168 C'=0x350 D=0x1B4.
G = 0b10110111001
OFF = {'A': 0x0FC, 'B': 0x198, 'C': 0x168, "C'": 0x350, 'D': 0x1B4}
def check(m):
    r = m << 10
    for i in range(25, 9, -1):
        if r & (1 << i):
            r ^= G << (i - 10)
    return r
def blk(m, o):
    return (m << 10) | (check(m) ^ OFF[o])
def bits(b):
    return ''.join('1' if b & (1 << i) else '0' for i in range(25, -1, -1))
PI, PTY = 0x7A01, 3   # programme type 3: Information
ps = b'HELLO RD'
rt = b'Hand-made RDS fixture\r'
rt = rt + b' ' * (-len(rt) % 4)
groups = []
for seg in range(4):
    groups.append(('A', PI, 0x0000 | (PTY << 5) | seg, 0xE0CD, ps[2*seg] << 8 | ps[2*seg+1]))
for seg in range(len(rt) // 4):
    c = rt[4*seg:4*seg+4]
    groups.append(('A', PI, 0x2000 | (PTY << 5) | seg, c[0] << 8 | c[1], c[2] << 8 | c[3]))
# 4A: 2026-12-01 (MJD 61375) 04:30 UTC, local offset +5:30 (11 half hours).
mjd, h, mi = 61375, 4, 30
groups.append(('A', PI, 0x4000 | (PTY << 5) | (mjd >> 15), ((mjd & 0x7FFF) << 1) | (h >> 4), ((h & 15) << 12) | (mi << 6) | 11))
# 0B: PI in block C', the name's first segment again.
groups.append(('B', PI, 0x0800 | (PTY << 5) | 0, PI, ps[0] << 8 | ps[1]))
out = []
for v, a, b, c, d in groups:
    out.append(bits(blk(a, 'A')) + bits(blk(b, 'B')) + bits(blk(c, 'C' if v == 'A' else "C'")) + bits(blk(d, 'D')))
print('# RDS data bits (before differential coding), one group a line, made by hand (tools: a 30-line Python script')
print('# separate from crate::rds): PI 7A01, PTY 3, PS "HELLO RD", RT "Hand-made RDS fixture", CT 2026-12-01 04:30 UTC')
print('# +05:30, then a 0B group.')
print('\n'.join(out))
