"""Linux PTY smoke test: cargo build --release && python3 tests/tui_jobs.py (pexpect)."""
import os
from pathlib import Path
import sqlite3
import tempfile
import time

import pexpect

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    sessions = root / '.gap-harness/sessions/demo'
    sessions.mkdir(parents=True)
    for i in range(3):
        (sessions / f'{i}.jsonl').write_text(
            '{"type":"message","id":"e_1","message":{"role":"assistant","content":"test"}}\n')
    (root / 'model.json').write_text('"codex/demo"')
    mock = root / 'mock'
    mock.write_text('''#!/usr/bin/env python3
import os, time
from pathlib import Path
root = Path(__file__).parent
with (root / 'calls').open('a') as f:
    print(os.getpid(), file=f)
while not (root / str(os.getpid())).exists():
    time.sleep(.05)
print('{"status":"completed","text":"mock review","usage":{"inputTokens":123,"outputTokens":45,"requests":1}}')
''')
    mock.chmod(0o700)
    env = dict(os.environ, GAP_HOME=tmp, GAP_DOCTOR_HOME=tmp, GAP_HARNESS_BIN=str(mock))
    ui = pexpect.spawn('target/release/gap-doctor', env=env, dimensions=(40, 150),
                       timeout=4, encoding='utf8')
    def wait(text):
        ui.expect(r'(?:\x1b\[[0-9;]*[a-zA-Z])*'.join(text))

    try:
        wait('会话')
        f2, f3, f4 = '\x1bOQ', '\x1bOR', '\x1bOS'
        ui.send('aAg')
        assert ui.expect(['尚', '启动', pexpect.TIMEOUT], timeout=.4) == 2
        assert not (root / 'calls').exists()
        ui.send(f2 + f3)
        wait('重复提交')
        time.sleep(.3)
        ui.send('j' + f2 + 'j' + f3)
        wait('已有 2')
        time.sleep(.3)
        first, second = (root / 'calls').read_text().splitlines()
        ui.send('kx')
        wait('已取消审核')
        assert not Path('/proc', second).exists()
        ui.send('h')
        time.sleep(.2)
        (root / first).touch()
        wait('168')
        ui.send('r' + f2)
        wait('未调用模型')
        ui.send('j' + f4)
        time.sleep(.5)
        first, second, third = (root / 'calls').read_text().splitlines()
        ui.send('q')
        ui.expect(pexpect.EOF)
        assert not Path('/proc', third).exists()
        with sqlite3.connect(root / 'doctor.sqlite3') as db:
            assert db.execute('select count(*) from reports').fetchone() == (1,)
    finally:
        ui.close(force=True)
