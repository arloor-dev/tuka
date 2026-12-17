"""One source of truth for the CLI matrix and the replay output contract."""
SCENES = ('S1', 'S3', 'S5', 'S6', 'S7', 'S8', 'idle')
SUITES = ('build', 'unit', 'driver', 'selection', 'table', 'highlight', 'quote', 'stream',
          'workspace', 'gallery', 'accessibility', 'isolation')
MARKERS = {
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
    verify = case if case in ('panes', 'edges', 'highlight', 'quote', 'stream') else '1'
    env = dict(TUKA_TIMELINE_RENDERER='virtual', TUKA_BENCH_SCENE=scene, TUKA_BENCH_VERIFY=verify)
    if case in ('workspace', 'quote', 'stream', 'ax', 'isolation'):
        env['TUKA_BENCH_WORKSPACE'] = '1'
    if case == 'ax':
        env['TUKA_BENCH_AX'] = '1'
    return env


def validate(case, code, text):
    if case == 'ax' and code == 2 and 'foreground' in text:
        raise EnvironmentMismatch('AX foreground unavailable')
    if code:
        raise RuntimeError(f'replay exit {code}: {text[-480:]}')
    marker = MARKERS.get(case, MARKERS['workspace'])
    passed = [line for line in text.splitlines() if line.startswith('PASS: ')]
    if not any(line.startswith('PASS: ' + marker) for line in passed):
        raise AssertionError('missing PASS: ' + marker)
    if case in ('workspace', 'ax', 'isolation'):
        for follow in ('true', 'false'):
            if not any(line.startswith('PASS: final, done, session replay; follow=' + follow + ',') for line in passed):
                raise AssertionError('missing final anchor: ' + follow)
    if case == 'ax' and ('PASS: AX code, table and full response copy callbacks' not in passed
                         or not any(line.endswith('AX=true') for line in passed)):
        raise AssertionError('AX callbacks or active tree not verified')


class EnvironmentMismatch(Exception):
    """Only these failures may invalidate and repeat a pair."""
