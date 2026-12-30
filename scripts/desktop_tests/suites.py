"""One source of truth for the CLI matrix and the replay output contract."""
import re

PTY_CASES = ('pty-input', 'pty-window', 'pty-tray')
SCENES = ('S1', 'S3', 'S5', 'S6', 'S7', 'S8', 'idle')
SUITES = ('build', 'unit', 'driver', 'selection', 'table', 'highlight', 'quote', 'stream',
          'workspace', 'logs', 'terminal', 'gallery', 'accessibility', 'isolation')
MARKERS = {
    'logs': 'independent shell scrolling and responsive layout',
    'session-runs': 'native shared queue paused and edited',
    'async-client': 'native task card opened fixture stdout and confirmed cancellation',
    'terminal': 'terminal, focus, workspace, staging, quote, cleanup',
    'panes': 'isolated timeline and subagent selections',
    'cross': 'cross-screen drag, all 300 blocks',
    'edges': 'held drag scrolls up/down',
    'table': '3 fast frames, 0 eager line maps',
    'highlight': 'highlighted 2000 lines, anchor and copy',
    'quote': 'shortcut, bubble, draft, caret, focus',
    'stream': 'offscreen streaming, history anchor',
    'workspace': 'wheel, stream anchor, scrollbar, jump',
}


def plan(args, platform):
    if args.level == 'smoke':
        return ['driver', 'workspace']
    if args.level == 'performance':
        return list(dict.fromkeys(args.scenes or SCENES))
    if args.level == 'soak':
        return ['soak']
    cases = []
    for suite in dict.fromkeys(args.suite or SUITES):
        if suite == 'selection':
            cases.extend(['panes', 'cross', 'edges'])
        elif suite == 'accessibility':
            cases.append('ax' if platform == 'macos' else 'uia')
        else:
            cases.append(suite)
    if args.level == 'full':
        cases.extend(dict.fromkeys(args.scenes or SCENES))
        cases.append('soak')
    return cases


def replay_env(case):
    scene = {'highlight': 'S7', 'table': 'S11'}.get(case, 'S6')
    verify = case if case in ('panes', 'edges', 'highlight', 'quote', 'stream', 'logs', 'terminal', 'async-client', 'session-runs') else '1'
    env = dict(TUKA_TIMELINE_RENDERER='virtual', TUKA_BENCH_SCENE=scene, TUKA_BENCH_VERIFY=verify)
    if case in ('workspace', 'quote', 'stream', 'logs', 'terminal', 'ax', 'isolation', 'async-client', 'session-runs'):
        env['TUKA_BENCH_WORKSPACE'] = '1'
    if case == 'ax':
        env['TUKA_BENCH_AX'] = '1'
    return env


def percentiles(text, prefix, unit, expected=None):
    rows = re.findall(r'^' + re.escape(prefix) + r' n=(\d+) ' + unit +
                      r'=(\d+)/(\d+)/(\d+)$', text, re.M)
    if len(rows) != 1:
        raise AssertionError('missing or ambiguous ' + prefix)
    n, p50, p95, p99 = map(int, rows[0])
    if not n or (expected is not None and n != expected) or not p50 <= p95 <= p99:
        raise AssertionError('invalid ' + prefix)
    return dict(n=n, p50=p50, p95=p95, p99=p99)


def terminal_profiles(text):
    if 'terminal-lifecycle: sessions=100 remaining=0' not in text.splitlines():
        raise AssertionError('incomplete terminal lifecycle')
    profiles = {}
    for size in ('96x20', '200x60'):
        cols = int(size.split('x')[0])
        for case in ('edit', 'cursor', 'idle'):
            key = size + ' ' + case
            prefix = 'terminal-profile: ' + key
            lines = [line for line in text.splitlines() if line.startswith(prefix + ' ')]
            if len(lines) != 1:
                raise AssertionError('missing or ambiguous ' + key)
            timing, _, cells = lines[0].partition(' converted=')
            sample = percentiles(timing, prefix, 'ns', 1000)
            if not cells.isdecimal() or int(cells) % cols:
                raise AssertionError('invalid conversion count: ' + key)
            converted = int(cells)
            if (case == 'idle' and converted) or (case == 'edit' and
                                                  not cols * 1000 <= converted <= cols * 2000):
                raise AssertionError('excess or missing conversion: ' + key)
            profiles[key] = dict(sample, converted=converted)
    return dict(snapshot_ns=profiles, contention_us=percentiles(
        text, 'terminal-contention: images=1000', 'wait_us'))


def validate(case, code, text, macos=False):
    if case == 'ax' and code == 2 and 'foreground' in text:
        raise EnvironmentMismatch('AX foreground unavailable')
    if code:
        raise RuntimeError(f'replay exit {code}: {text[-480:]}')
    passed = [line for line in text.splitlines() if line.startswith('PASS: ')]
    if case in PTY_CASES:
        if case == 'pty-input':
            percentiles(text, 'terminal-input-paint:', 'us', 200)
            required = ['routing', 'preview', 'keys', 'paste', 'quote', 'clipboard', 'quote-limits',
                        'divider-true', 'divider-false', 'sources', 'replaced', 'groups', 'cmd-w', 'closed']
        else:
            required = ['restored', 'cancelled', 'reaped', case]
        if any('PASS: PTY ' + stage not in passed for stage in required):
            raise AssertionError('incomplete PTY phases: ' + str(passed))
        if 'shutdown deadline exceeded' in text:
            raise AssertionError('terminal shutdown deadline exceeded')
        return
    marker = MARKERS.get(case, MARKERS['workspace'])
    if not any(line.startswith('PASS: ' + marker) for line in passed):
        raise AssertionError('missing PASS: ' + marker)
    if case == 'terminal':
        percentiles(text, 'terminal-paint:', 'ns')
        percentiles(text, 'terminal-ui: images=1000', 'wait_us')
        if not re.search(r'^terminal-runs: rebuilt=[1-9]\d*$', text, re.M):
            raise AssertionError('missing terminal run count')
        if 'terminal-hidden: renders=0' not in text.splitlines():
            raise AssertionError('hidden terminal redrew or probe missing')
        if macos and 'PASS: terminal AX grid, panel and controls' not in passed:
            raise AssertionError('missing terminal AX')
        counts = re.search(r'100000 lines in .+, grid renders=(\d+), workspace renders=(\d+), timeline renders=(\d+)', text)
        if not counts or not 0 < int(counts[1]) < 1000 or max(map(int, counts.groups()[1:])) >= 100:
            raise AssertionError('invalid terminal render counts')
    if case in ('workspace', 'ax', 'isolation'):
        for follow in ('true', 'false'):
            if not any(line.startswith('PASS: final, done, session replay; follow=' + follow + ',') for line in passed):
                raise AssertionError('missing final anchor: ' + follow)
    if case == 'ax' and ('PASS: AX code, table and full response copy callbacks' not in passed
                         or not any(line.endswith('AX=true') for line in passed)):
        raise AssertionError('AX callbacks or active tree not verified')


class EnvironmentMismatch(Exception):
    """Only these failures may invalidate and repeat a pair."""
