from ctypes import CDLL, c_int, c_char_p, c_void_p, c_int64, POINTER, string_at, memset
from pathlib import Path

dll=CDLL(str(Path(__file__).resolve().with_name('shared-scratch.dll')))
dll.goose_init.argtypes=(c_int, POINTER(c_char_p))
dll.goose_init.restype=dll.goose_exit.restype=None
dll.goose_init(0, None)
try:
    for name in ['k9_slab_open','k9_stream_open']:
        getattr(dll,name).restype=c_void_p
    for name in ['k9_slab_size','k9_stream_size']:
        getattr(dll,name).restype=c_int64
    a=dll.k9_slab_open()
    an=dll.k9_slab_size()
    assert a and an==2<<20
    memset(a,42,an)
    h=dll.k9_stream_open()
    hn=dll.k9_stream_size()
    assert h and hn==64+262144
    assert a+an<=h or h+hn<=a
    assert string_at(h+64,hn-64)==bytes(hn-64)
    modes=string_at(h,64)
    assert set(modes)<={0,1}
    memset(h+64,137,hn-64)
    assert dll.k9_slab_open()==a and dll.k9_stream_open()==h
    assert string_at(a,an)==bytes([42])*an and string_at(h,64)==modes
    assert string_at(h+64,hn-64)==bytes([137])*(hn-64)
    print('Goose arena lifetime, boundaries and isolation OK. Repeat-only classes', [i for i,n in enumerate(modes) if n])
finally:
    dll.goose_exit()
