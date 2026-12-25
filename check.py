"""Run against a local server. Optional arguments: paths to real test files."""
import hashlib, json, os, random, struct, sys, time, urllib.request, urllib.error
from pathlib import Path

base = os.environ.get('URL', 'http://127.0.0.1:8080') + '/v1/'

def post(method, data):
    start = time.perf_counter()
    req = urllib.request.Request(base + method, data, {'Content-Type': 'application/octet-stream'})
    with urllib.request.urlopen(req, timeout=220) as r:
        assert r.status == 200 and r.headers.get_content_type() == 'application/octet-stream'
        return r.read(), round((time.perf_counter() - start)*1000)

def samples():
    if len(sys.argv)>1:
        for path in sys.argv[1:]:
            yield path, Path(path).read_bytes()
        return
    rng = random.Random(42)
    yield 'empty', b''
    yield 'one', b'\xff'
    for byte in range(0xa0, 0xa4):
        yield f'one-reserved-tag-{byte:02x}', bytes([byte])
    yield 'zeros', bytes(262144)
    yield 'sparse', rng.randbytes(16)+bytes(20000)+b'x'+bytes(80000)
    sparse16 = bytearray(16384)
    for i in rng.sample(range(len(sparse16)), 450):
        sparse16[i] = rng.randrange(1, 256)
    yield 'sparse-dat-like', bytes(sparse16)
    sparse = bytearray(262144)
    for _ in range(3200):
        sparse[rng.randrange(len(sparse))] = rng.randrange(1, 256)
    yield 'sparse-random-gaps', bytes(sparse)
    bursts = bytearray(16384)
    for start in (0, 1600, 4567, 15200, len(bursts)-96):
        bursts[start:start+96] = bytes([7, 11, 31, 11])*24
    yield 'sparse-bursts', bytes(bursts)
    yield 'sparse-constant', bytes(1 if i%71==0 else 255 for i in range(16384))
    burst_edges = bytearray(16384)
    burst_edges[:73] = b'\x07' * 73
    burst_edges[-91:] = b'\x0b' * 91
    yield 'sparse-burst-edges', bytes(burst_edges)
    yield 'random', rng.randbytes(65536)
    mp4 = (len(b'ftypisom\x00\x00\x00\x00').to_bytes(4, 'big') +
           b'ftypisom\x00\x00\x00\x00' + (8).to_bytes(4, 'big') + b'mdat')
    yield 'mp4', mp4
    yield 'mp3', b'\xff\xfb\x90\x64' + bytes([0x55]) * (417 - 4)
    cr2 = bytearray(22)
    cr2[:4] = b'II*\x00'
    cr2[4:8] = (16).to_bytes(4, 'little')
    cr2[8:12] = b'CR\x02\x00'
    cr2[12:16] = (16).to_bytes(4, 'little')
    yield 'cr2', bytes(cr2)
    yield 'text', Path('src/codec.rs').read_bytes()
    yield 'english-repeated-phrases', (b'The compression method predicts patterns in English text. '
          b'The compression method predicts patterns in English text.\r\n' * 1200)
    yield 'csv-repeated-values', ('id,country,status,note\r\n' + ''.join(
          f'{i},United States,Qualified,"same, repeated note"\r\n' for i in range(256))).encode()
    yield 'binary-record-xor', b''.join(struct.pack('<IIII', i, i*20, i%997, i%7) for i in range(12000))
    delta_rng = random.Random(2027)
    timestamp = 1_700_000_000
    delta_records = []
    for i in range(4096):
        timestamp = (timestamp + (60 if delta_rng.randrange(100) < 96 else delta_rng.choice((-20,10,100,180)))) & 0xffffffff
        delta_records.append((i, timestamp, delta_rng.randrange(1000), i%8))
    yield 'binary-skewed-deltas', b''.join(struct.pack('<IIII', *row) for row in delta_records)
    yield 'json-skewed-deltas', json.dumps([{'id':i,'time':t,'value':v} for i,t,v,_ in delta_records]).encode()
    yield 'json', json.dumps([{'id':i,'value':'длинная строка для проверки повторений','key':i%50} for i in range(1000)],ensure_ascii=False).encode()
    rows = [{'id':f'X{i:04}', 'meta':{'count':110-i, 'label':'город, "А"\\Б'},
             'value':['', 'текст', 'x,y'][i%3], 'negative':-700+i*13,
             'jitter':(i*i*37)%1000-500, 'flag':i%2==0} for i in range(100)]
    yield 'json-template', json.dumps({'rows':rows}, ensure_ascii=False, indent=2).replace('\n','\r\n').encode()
    yield 'repeat', b'abcde'*50000
    yield 'csv', rng.randbytes(16)+''.join(f'{i},Москва,{rng.randrange(5000)},2026-05-{i%28+1:02}\r\n' for i in range(12000)).encode()
    yield 'records', b''.join(struct.pack('<IIII', i, i*20, rng.randrange(1000), i%5) for i in range(25600))
    yield 'blocks', rng.randbytes(1048576)+b'hello'*2000

assert json.load(urllib.request.urlopen(base+'health')) == {'status':'ok'}
with urllib.request.urlopen(base.replace('/v1/','')+'/') as r:
    assert 'Архиватор Онлайн'.encode() in r.read()
for asset in ('style.css','app.js','favicon.svg','fonts/handjet-bold-700.ttf'):
    with urllib.request.urlopen(base.replace('/v1/','')+'/'+asset) as r:
        assert r.status==200 and len(r.read())>0
assert post('decompress', post('compress', iter([b'ab',b'cd']))[0])[0]==b'abcd'
archives=[]
for name,data in samples():
    arc,ms=post('compress',data)
    assert len(arc)<=len(data)+5
    if len(data)==1 and data[0] not in range(0xa0, 0xa4):
        assert len(arc)==1
    elif len(data)<2:
        assert len(arc)==len(data)+1
    archives.append((name,len(data),hashlib.sha256(data).digest(),arc,ms))
print('file input archive ratio encode_ms decode_ms')
for name,n,digest,arc,ms in reversed(archives):
    decoded,dt=post('decompress',arc)
    assert hashlib.sha256(decoded).digest()==digest,name
    print(name,n,len(arc),round(n/len(arc),3),ms,dt)
print('total ratio',round(sum(x[1] for x in archives)/sum(len(x[3]) for x in archives),3))
for bad in (b'',b'not an archive',b'SL1',arc[:-1],arc+b'x'):
    try:
        post('decompress',bad)
        raise AssertionError('invalid archive accepted')
    except urllib.error.HTTPError as e:
        assert e.code==400 and json.load(e)['error']['code']=='bad_archive'
