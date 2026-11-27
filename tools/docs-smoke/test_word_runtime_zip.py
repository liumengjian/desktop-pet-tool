"""Exercise the exact production extraction script with safe and hostile ZIP entries."""
from pathlib import Path
import os, re, stat, subprocess, tempfile, zipfile
root=Path(__file__).resolve().parents[2]
source=(root/'src-tauri/src/docs/word_runtime.rs').read_text(encoding='utf-8')
script=re.search(r'let script = r#"([\s\S]*?)"#;',source).group(1)
with tempfile.TemporaryDirectory(prefix='dpt-zip-regression-') as tmp:
    base=Path(tmp);runner=base/'extract.ps1';runner.write_text(script,encoding='utf-8')
    for label,name,symlink,success in (
        ('normal','program/example.txt',False,True),
        ('parent','../escaped.txt',False,False),
        ('absolute','C:/escaped.txt',False,False),
        ('symlink','program/link',True,False),
    ):
        archive=base/(label+'.zip');destination=base/label;destination.mkdir()
        with zipfile.ZipFile(archive,'w') as z:
            info=zipfile.ZipInfo(name)
            if symlink: info.create_system=3;info.external_attr=(stat.S_IFLNK|0o777)<<16
            z.writestr(info,b'test')
        env=dict(os.environ,DPT_WORD_DEST=str(destination),DPT_WORD_ZIP=str(archive))
        child=subprocess.Popen(['powershell.exe','-NoProfile','-NonInteractive','-File',str(runner)],env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,creationflags=0x08000000)
        print(f'{label}: extraction PID={child.pid}; ports=none',flush=True)
        stdout,stderr=child.communicate(timeout=30)
        assert (child.returncode==0)==success,(label,stderr.decode(errors='replace'))
        assert not (base/'escaped.txt').exists()
        if success: assert (destination/name).read_bytes()==b'test'
print('Production ZIP path/link rejection: PASS')
