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


def validate(case, code, text, macos=False):
    if case == 'ax' and code == 2 and 'foreground' in text:
        raise EnvironmentMismatch('AX foreground unavailable')
    if code:
        raise RuntimeError(f'replay exit {code}: {text[-480:]}')
    passed = [line for line in text.splitlines() if line.startswith('PASS: ')]
    if case in PTY_CASES:
        if case == 'pty-input':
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
