#!/usr/bin/env python3
"""向 Windows PE 追加 .rsrc 资源段，注入应用图标（RT_ICON + RT_GROUP_ICON）。
用法: python3 scripts/inject-win-icon.py <exe路径> <ico路径>
ico 需为多尺寸 PNG-ICO；取 256 那张作 RT_ICON 数据。
"""
import struct, sys, io

exe_path, ico_path = sys.argv[1], sys.argv[2]
b = bytearray(open(exe_path, "rb").read())

e_lfanew = struct.unpack_from("<I", b, 0x3C)[0]
nsec = struct.unpack_from("<H", b, e_lfanew + 6)[0]
optsize = struct.unpack_from("<H", b, e_lfanew + 20)[0]
sec_off = e_lfanew + 24 + optsize

# 最后一个 section 的 VA + VSize -> 新段 RVA
last = nsec - 1
so = sec_off + last * 40
last_va = struct.unpack_from("<I", b, so + 12)[0]
last_vs = struct.unpack_from("<I", b, so + 8)[0]
rva = (last_va + last_vs + 0xFFF) & ~0xFFF

# ICO 拆出各尺寸 PNG blob，取 256
ic = open(ico_path, "rb").read()
nent = struct.unpack_from("<H", ic, 4)[0]
entries = []
for i in range(nent):
    o = 6 + 16 * i
    w, h, cc, rs, planes, bits, sz, off = struct.unpack_from("<BBBBHHII", ic, o)
    entries.append((w or 256, ic[off:off + sz]))
w256, blob256 = max(entries, key=lambda e: e[0])

# GRPICONDIR + GRPICONDIRENTRY
grp = struct.pack("<HHH", 0, 1, 1)
grp += struct.pack("<BBBBHHII", 0, 0, 0, 0, 1, 32, len(blob256), 1)
G, I = len(grp), len(blob256)

# 资源树（段内偏移）
ROOT, RTICON_DIR, RTGRp_DIR, DE_ICON, DE_GRP, GRP_DATA, ICON_DATA = 0, 32, 56, 80, 96, 112, 112 + G
total = 112 + G + I
sec = bytearray(total)

def dirhdr(ne):
    # Characteristics(2) TimeDate(4) Maj(2) Min(2) NumName(2) NumId(2) = 16B
    return struct.pack("<HIIHHH", 0, 0, 0, 0, ne, 0)

def entry(key, off):
    return struct.pack("<II", key, off)

def dataentry(r, size):
    # OffsetToData(4) Size(4) CodePage(4) Reserved(4) = 16B
    return struct.pack("<IIII", rva + r, size, 0, 0)

sec[0:32] = dirhdr(2) + entry(3, 0x80000000 | RTICON_DIR) + entry(14, 0x80000000 | RTGRp_DIR)
sec[RTICON_DIR:RTICON_DIR + 24] = dirhdr(1) + entry(1, 0)
sec[RTGRp_DIR:RTGRp_DIR + 24] = dirhdr(1) + entry(1, 0)
sec[DE_ICON:DE_ICON + 16] = dataentry(GRP_DATA + G, I)   # RT_ICON -> icon blob
sec[DE_GRP:DE_GRP + 16] = dataentry(GRP_DATA, G)         # RT_GROUP_ICON -> grp
sec[GRP_DATA:GRP_DATA + G] = grp
sec[ICON_DATA:ICON_DATA + I] = blob256

# 追加段：对齐 FileAlignment（取 0x1000 保守）
fa = 0x1000
pad = (-len(b)) % fa
b += b"\x00" * pad
ptr = len(b)
b += sec

# 新 section header
struct.pack_into("<H", b, e_lfanew + 6, nsec + 1)
so = sec_off + nsec * 40
assert len(b) >= so + 40, "no room for section header"
hdr = b".rsrc\x00\x00\x00"
hdr += struct.pack("<IIII", total, rva, len(sec), ptr)  # vsize,va,rawsize,ptr
hdr += struct.pack("<IHH", 0x40000040, 0, 0)            # chars,relnum,len
hdr += struct.pack("<QQ", 0, 0)
b[so:so + 40] = hdr

open(exe_path, "wb").write(bytes(b))
print(f"injected .rsrc rva={rva:#x} size={total} -> {exe_path}")