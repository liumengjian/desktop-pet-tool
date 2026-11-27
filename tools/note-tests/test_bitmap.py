"""Decode production BMP bytes with OpenCV to check orientation and channel order."""
from pathlib import Path
import tempfile, subprocess
import cv2
import numpy as np
root=Path(__file__).resolve().parents[2]
source=(root/'src-tauri/src/note/mod.rs').read_text(encoding='utf-8')
start=source.index('fn desktop_bitmap(')
end=source.index('\n}\n',start)+3
with tempfile.TemporaryDirectory(prefix='note-bitmap-') as tmp:
    folder=Path(tmp)
    main=source[start:end]+'''\nfn main() {
    let pixels=[0u8,0,255,0, 0,255,0,0, 255,0,0,0, 255,255,255,0];
    std::fs::write(std::env::args().nth(1).unwrap(),desktop_bitmap(2,2,&pixels)).unwrap();
}\n'''
    (folder/'test.rs').write_text(main,encoding='utf-8')
    subprocess.run(['rustc','--edition','2021',str(folder/'test.rs'),'-o',str(folder/'test.exe')],check=True)
    subprocess.run([str(folder/'test.exe'),str(folder/'test.bmp')],check=True)
    image=cv2.imdecode(np.fromfile(folder/'test.bmp',dtype=np.uint8),cv2.IMREAD_COLOR)
    assert image.shape==(2,2,3)
    assert image.reshape(-1,3).tolist()==[[0,0,255],[0,255,0],[255,0,0],[255,255,255]]
print('Native BMP decoder round-trip: PASS (orientation, RGB channels, transparent GDI alpha)')
