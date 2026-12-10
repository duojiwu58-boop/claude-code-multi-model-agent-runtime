"""Inspect installed protocol descriptors without executing the official GUI."""
import base64
import io
import json
import re
import struct
import zipfile
from pathlib import Path

INSTALL = Path(r'C:\Users\bobwu\AppData\Local\Programs\antigravity')

def fields(blob):
    pos = 0
    def vi():
        nonlocal pos
        n = shift = 0
        while True:
            b = blob[pos]; pos += 1
            n |= (b & 127) << shift
            if b < 128: return n
            shift += 7
    while pos < len(blob):
        key = vi(); wire = key & 7
        if wire == 0: value = vi()
        elif wire == 2:
            size = vi(); value = blob[pos:pos+size]; pos += size
        elif wire in (1, 5):
            size = 8 if wire == 1 else 4
            value = blob[pos:pos+size]; pos += size
        else: raise ValueError(wire)
        yield key >> 3, value

def load():
    blob = (INSTALL/'resources/bin/language_server.exe').read_bytes()
    source = None
    for match in re.finditer(b'PK\x05\x06', blob):
        end = match.start()+22
        if end > len(blob): continue
        end += struct.unpack_from('<H', blob, match.start()+20)[0]
        try:
            z = zipfile.ZipFile(io.BytesIO(blob[:end]))
            if 'main.js' in z.namelist():
                source = z.read('main.js').decode(); break
        except (ValueError, zipfile.BadZipFile): pass
    assert source
    messages = {}; services = {}
    for enc in re.findall(r'\bod\("([A-Za-z0-9+/=]+)"', source):
        for tag, value in fields(base64.b64decode(enc+'='*(-len(enc)%4))):
            if tag not in (4, 6): continue
            rows = list(fields(value))
            name = next(v.decode() for k,v in rows if k == 1)
            if tag == 4:
                messages[name] = [{k:(v.decode() if isinstance(v,bytes) else v) for k,v in fields(row) if k in (1,3,4,5,6,10)} for t,row in rows if t==2]
            else:
                services[name] = [{k:v.decode() for k,v in fields(row) if k in (1,2,3)} for t,row in rows if t==2]
    return source, messages, services

def camel(s):
    parts=s.split('_'); return parts[0]+''.join(p.title() for p in parts[1:])

def native_disable(messages):
    config={}
    for row in messages['CascadeToolConfig']:
        target=messages.get(row.get(6,'').split('.')[-1], [])
        names={r[1] for r in target}
        if row[1]=='mcp': continue
        if 'force_disable' in names: config[camel(row[1])]={'forceDisable':True}
    return config

if __name__=='__main__':
    _,m,s=load()
    print(json.dumps({'nativeDisable':native_disable(m),'services':{k:[r for r in v if any(x in r[1].lower() for x in ('tool','mcp','interaction','cascade'))] for k,v in s.items()}},indent=2))
