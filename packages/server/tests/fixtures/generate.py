# Generates the synthetic test fixtures (no third-party images).
# Usage: python3 generate.py . && sips -s format jpeg -s formatOptions 85 gradient.png --out gradient.jpg
# (any PNG→JPEG converter works for gradient.jpg).
import zlib, struct, sys, math
def png(path, w, h, alpha=False):
    rows=[]
    for y in range(h):
        row=bytearray([0])
        for x in range(w):
            r=int(255*x/(w-1)); g=int(255*y/(h-1)); b=int(127+127*math.sin((x+y)/23))
            row+=bytes([r,g,b]) + (bytes([int(255*(1-x/(w-1)))]) if alpha else b'')
        rows.append(bytes(row))
    raw=b''.join(rows)
    def chunk(t,d): return struct.pack('>I',len(d))+t+d+struct.pack('>I',zlib.crc32(t+d)&0xffffffff)
    ihdr=struct.pack('>IIBBBBB',w,h,8,6 if alpha else 2,0,0,0)
    open(path,'wb').write(b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',ihdr)+chunk(b'IDAT',zlib.compress(raw,9))+chunk(b'IEND',b''))
out=sys.argv[1]
png(out+'/gradient.png',320,240)
png(out+'/alpha.png',160,120,alpha=True)
