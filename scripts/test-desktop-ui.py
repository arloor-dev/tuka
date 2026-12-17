"""Run only Tuka's synthetic, opt-in Debug Kit windows. Standard library only."""
import argparse
import json
import os
from pathlib import Path
import queue
import subprocess
import threading
import time


def require(condition, detail):
    if not condition:
        raise AssertionError(detail)


class Driver:
    def __init__(self, binary):
        self.deadline = time.monotonic() + 75
        env = {k: v for k, v in os.environ.items()
               if not k.startswith(('TUKA_BENCH_', 'GPUI_KIT_DRIVER'))}
        env['GPUI_KIT_DRIVER'] = 'stdin'
        self.proc = subprocess.Popen([binary, '--ui-driver'], env=env,
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     text=True, encoding='utf-8', bufsize=1)
        self.lines = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        try:
            for line in self.proc.stdout:
                self.lines.put(line)
        finally:
            self.lines.put(None)

    def send(self, command, *, timeout=8, ok=True):
        self.proc.stdin.write(command + '\n')
        self.proc.stdin.flush()
        try:
            line = self.lines.get(timeout=max(0, min(timeout, self.deadline - time.monotonic())))
        except queue.Empty as e:
            raise TimeoutError(command) from e
        require(line, f'EOF during {command}: {self.proc.poll()}')
        reply = json.loads(line)
        require(reply.get('ok') is ok, (command, reply))
        return reply

    def close(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        self.proc.stdout.close()
        self.proc.stdin.close()

    def node(self, selector, present=True):
        for _ in range(25):
            reply = self.send('find ' + selector)
            require(reply['count'] <= 1, ('ambiguous selector', selector, reply))
            if reply['count'] == int(present):
                return reply['elements'][0] if present else None
            self.send('wait 40')
        raise AssertionError((selector, present, reply))

    def click(self, selector):
        self.node(selector)
        self.send('click ' + selector)

    def status(self, *values):
        text = self.node('id:result')['label']
        require(all(v in text for v in values), (values, text))


def run(d):
    for _ in range(30):
        windows = d.send('windows')['windows']
        if len(windows) == 2:
            break
        d.send('wait 60')
    else:
        raise AssertionError('offline windows not ready')
    # Win32 may report an empty title. Bind IDs to the actual fixture content.
    ids = {}
    for window in windows:
        d.send('target ' + str(window['id']))
        ids[d.node('id:result')['label'].split()[0]] = str(window['id'])
    require(set(ids) == {'Fixture-A', 'Fixture-B'}, ids)
    d.send('target ' + ids['Fixture-A'])
    d.status('Fixture-A ready')
    d.click('id:search')
    d.send('wait 120')
    d.send('type Demo')
    d.node('label:"Demo 2"')
    d.send('key down')
    d.send('key enter')
    d.node('id:command', False)
    d.status('Session("s2")', 'focus=true')
    d.click('id:search')
    d.send('wait 120')
    d.send('type >设置')
    d.node('label:设置')
    d.send('key escape')
    d.node('id:command', False)
    d.status('Session("s2")', 'focus=true')
    d.click('id:search')
    d.send('wait 120')
    d.send('type >设置')
    d.click('label:设置')
    d.node('id:command', False)
    d.status('Action("settings")', 'focus=true')
    d.click('id:question')
    d.send('wait 80')
    d.send('key down')
    require(d.node('id:hitl-opt:demo:first:0')['focused'], 'arrow focus')
    d.send('key enter')
    d.status('Alpha', 'tab=Some(0)', 'count=0')
    d.send('key space')
    d.status('"first": []')
    d.click('id:hitl-opt:demo:first:1')
    d.status('Beta', 'count=0')
    d.click('id:hitl-next-btn')
    d.send('wait 80')
    d.send('key 1')
    d.status('Gamma', 'tab=Some(1)', 'count=0')
    d.click('id:hitl-opt:demo:second:1')
    d.status('"second": ["Gamma", "Delta"]', 'count=0')
    d.click('id:hitl-tab:demo:0')
    d.status('tab=Some(0)', 'Beta', 'count=0')
    d.click('id:hitl-tab:demo:1')
    d.status('tab=Some(1)', '"second": ["Gamma", "Delta"]', 'count=0')
    d.click('label:其他或补充说明输入框')
    d.send('type 中文123')
    d.click('id:hitl-submit-btn')
    d.send('key enter')
    d.status('count=1', '"customText":"中文123"', '"selected":["Beta"]', '"selected":["Gamma","Delta"]')
    d.send('target ' + ids['Fixture-B'])
    d.status('Fixture-B ready', 'count=0')
    d.click('id:memory-save')
    d.node('label:请填写记忆名称')
    d.send('wait 80')
    d.send('type 记忆')
    d.node('label:请填写记忆名称', False)
    for value, invalid in [('25:61', True), ('09:08', False)]:
        d.click('label:HH:MM')
        d.send('key secondary-a')
        d.send('type ' + value)
        if invalid:
            d.click('id:schedule-check')
        d.node('id:schedule-error', invalid)
    d.click('id:sample:c:0:copy')
    d.click('id:inspect-copy')
    d.status('copy=true')
    d.click('id:theme')
    d.status('dark=true')
    d.click('id:gallery')
    d.status('page=Some(0)')
    d.click('id:img-viewer-next')
    d.status('page=Some(1)')
    d.click('id:img-viewer-close')
    d.status('page=None')
    d.send('target ' + ids['Fixture-A'])
    d.status('Fixture-A', 'count=1')
    d.send('quit')
    require(d.proc.wait(6) == 0, 'driver exited with errors')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith('GPUI_KIT_DRIVER')}
    denied = subprocess.run([binary, '--ui-driver'], env=env, capture_output=True, timeout=6)
    require(denied.returncode == 2, 'driver accepted without stdin opt-in')
    d = Driver(binary)
    try:
        run(d)
    finally:
        d.close()
    # A failed Kit command poisons that session's exit code. Never mask it in the main run.
    d = Driver(binary)
    try:
        require(d.send('not-a-command', ok=False).get('error'), 'expected diagnostic')
        try:
            d.send('wait 500', timeout=0.01)
        except TimeoutError:
            pass
        else:
            raise AssertionError('command timeout ignored')
    finally:
        d.close()
    print('PASS: search, answers, validation, code copy, theme, gallery, window isolation, negative cases')


if __name__ == '__main__':
    main()
