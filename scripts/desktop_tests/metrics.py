"""Version gates, separate from the legacy-vs-virtual renderer report."""
import json
import hashlib
import math
from statistics import median

from suites import EnvironmentMismatch

TIMINGS = ('cpu', 'first_ms', 'draw95', 'draw99', 'latency95')
IDLE = ('idle', 'cpu_5_15', 'paints_5_15')


def verify_binary(path, expected):
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    if digest != expected:
        raise ValueError('replay executable changed after build')
    return digest


def conditions(row):
    if row.get('excluded_reason'):
        raise EnvironmentMismatch(row['excluded_reason'])
    if row['hidden_s'] > 0 or row['inactive_s'] > .05:
        raise EnvironmentMismatch('hidden or inactive')
    if not row['display_before'] or row['display_before'] != row['display_after']:
        raise EnvironmentMismatch('display unavailable or changed')
    if row['renderer'] != 'virtual':
        raise ValueError('expected virtual workspace')
    return (row['size'], row['turns'], row['ax'], row['display_before'])


def memory_summary(row):
    if [p[0] for p in row['cache_samples']] != list(range(1, 61)):
        raise ValueError('expected 60 S4/S8 cache checkpoints')
    minutes = []
    for i in range(10):
        samples = [s for s in row['samples'] if i * 60 <= s[0] < (i + 1) * 60]
        cache = row['cache_samples'][6 * i + 5]
        minute = dict(rss=median(s[2] for s in samples)/2**20, cache=cache[1], loads=cache[2])
        if row['footprint_mb'] is not None:
            minute['footprint'] = median(s[3] for s in samples)/2**20
        else:
            counters = [s for s in row['system_memory'] if 'seconds' in s and
                        i * 60 <= s['seconds'] - 10 < (i + 1) * 60]
            for key in ('private_ws', 'gpu_shared', 'gpu_dedicated'):
                values = [s[key] for s in counters if s.get(key) is not None]
                if not values:
                    raise ValueError(f'missing {key} in minute {i+1}')
                minute[key] = median(values)/2**20
        minutes.append(minute)
    return minutes


def summarize(rows, scene, quick):
    keys = [*TIMINGS, 'distance', 'max_paint_gap', 'fps', 'rss_mb']
    if scene == 'idle':
        keys.extend(IDLE)
    if rows[0]['footprint_mb'] is not None:
        keys.append('footprint_mb')
    target = 600 if scene == 'soak' else 4 if quick else 40
    for r in rows:
        if abs(r['duration'] - target) > 1 or r['distance'] <= 0:
            raise ValueError('incomplete scroll')
        if any(r.get(key) is None or not math.isfinite(r[key]) for key in keys):
            raise ValueError('missing or invalid metrics')
    return {k: {'median': median(r[k] for r in rows),
                'worst': (min if k == 'fps' else max)(r[k] for r in rows)} for k in keys}


def gates(scene, stats, quick):
    failures = []
    for version, values in stats.items():
        if values['max_paint_gap']['worst'] >= 500:
            failures.append(version + ': paint gap >= 500ms')
    if quick or scene == 'soak':
        return failures
    a, b = ({k: v['median'] for k, v in stats[version].items()} for version in ('baseline', 'candidate'))
    for key in TIMINGS:
        if b[key] > a[key] * 1.1:
            failures.append(key + ' regression > 10%')
    if abs(b['distance'] - a['distance']) > .02 * a['distance']:
        failures.append('distance mismatch > 2%')
    limits = {'draw95': 8.33, 'draw99': 16.67}
    if scene in ('S3', 'S5', 'idle'):
        limits['cpu'] = 30
    if scene == 'idle':
        limits['cpu_5_15'] = .5
        if b['cpu_5_15'] > a['cpu_5_15'] + .2:
            failures.append('steady idle regression > 0.2pp')
    for key, limit in limits.items():
        if b[key] > limit:
            failures.append(f'{key} > {limit}')
    return failures


def compare(scene, config, measure, out):
    versions = ['baseline', 'candidate'] if config['baseline'] else ['candidate']
    count = 1 if config['quick'] or scene == 'soak' else 5
    rows = {v: [] for v in versions}
    reference = None
    attempts = []
    for rep in range(1, count + 1):
        order = versions if rep % 2 else versions[::-1]
        for attempt in range(1, 4):
            prefix = f'{scene}-{rep}-{attempt}'
            entry = dict(prefix=prefix, order=order)
            attempts.append(entry)
            try:
                pair = {v: measure(scene, v, rep, f'{prefix}-{v}') for v in order}
                modes = {conditions(r) for r in pair.values()}
                if len(modes) != 1 or reference is not None and reference not in modes:
                    raise EnvironmentMismatch('viewport, turns, AX or display mismatch')
                reference = modes.pop()
                for v, row in pair.items():
                    rows[v].append(row)
                entry['status'] = 'included'
                break
            except EnvironmentMismatch as exc:
                entry.update(status='invalid', reason=str(exc))
                if attempt == 3 or scene == 'soak':
                    raise
            except BaseException as exc:
                entry.update(status='failed', reason=str(exc))
                raise
            finally:
                (out / f'{scene}-attempts.json').write_text(json.dumps(attempts, indent=2), encoding='utf8')
    stats = {v: summarize(r, scene, config['quick']) for v, r in rows.items()}
    result = dict(count=count, conditions=reference, metrics=stats, attempts=attempts,
                  failures=gates(scene, stats, config['quick']))
    if scene == 'soak':
        result['minutes'] = {v: memory_summary(r[0]) for v, r in rows.items()}
    return result


def markdown(report):
    cfg = report['config']
    lines = [f"# {report['platform']} / {cfg['level']} — {report['status']}", '',
             f"Candidate `{cfg['head']}` (dirty: {cfg['dirty']}); baseline `{cfg['baseline'] or '—'}`.",
             f"{report.get('os', '')} / {report.get('cargo', '')} / Python {report.get('python', '—')}.",
             'See `report.json` for build hashes and `worker.log` for exceptions.', '']
    if cfg['baseline'] == cfg['head'] and not cfg['dirty']:
        lines.extend(['**A/A check**: same desktop sources on both sides.', ''])
    if cfg.get('archive_sha256'):
        lines.extend([f"Input archive SHA-256: `{cfg['archive_sha256']}`", ''])
    if cfg['quick']:
        lines.extend(['**Diagnostic only. Not a performance acceptance run.**', ''])
    for case in report['cases']:
        result = case.get('result')
        detail = ''
        if isinstance(result, dict) and 'sha256' in result:
            detail = f" — `{result['sha256'][:12]}`"
        elif isinstance(result, dict) and 'passed' in result:
            detail = f" — {result['passed']} passed, {result['ignored']} ignored"
            if 'grid_p50_us' in result:
                detail += f"; grid echo P50/P95 {result['grid_p50_us']}/{result['grid_p95_us']} µs (not display latency)"
        elif case.get('error'):
            detail = ' — ' + case['error'].splitlines()[0][:200]
        lines.append(f"- {case['name']}: {case['status']} ({case['seconds']}s){detail}")
    for failure in report['failed']:
        lines.append(f'- Failed: {failure}')
    for case in report['cases']:
        result = case.get('result')
        if not isinstance(result, dict) or 'metrics' not in result:
            continue
        size, turns, ax, display = result['conditions']
        lines.extend(['', f"## {case['name']} × {result['count']}", '',
                      f'{size}, turns={turns}, AX={ax}, {display}', '',
                      'CPU: % of a core; timings: ms; memory: MiB. Median (worst).', '',
                      '|Metric|Baseline|Candidate|Δ median|', '|---|---:|---:|---:|'])
        stats = result['metrics']
        for key in stats['candidate']:
            values = [stats.get(v, {}).get(key) for v in ('baseline', 'candidate')]
            cells = [f"{m['median']:.3f} ({m['worst']:.3f})" if m else '—' for m in values]
            delta = '—'
            if values[0]:
                a, b = (m['median'] for m in values)
                if key in ('idle', 'cpu_5_15'):
                    delta = f'{b-a:+.3f} pp'
                elif a:
                    delta = f'{b/a-1:+.1%}'
            lines.append(f'|{key}|{cells[0]}|{cells[1]}|{delta}|')
        for issue in result['failures']:
            lines.append('\nFailed: ' + issue)
        for version, minutes in result.get('minutes', {}).items():
            lines.extend(['', f'### {version} memory by minute (MiB)', '',
                          '|Minute|' + '|'.join(minutes[0]) + '|', '|---:' * (len(minutes[0])+1) + '|'])
            for i, row in enumerate(minutes, 1):
                lines.append(f'|{i}|' + '|'.join(f'{v:.2f}' for v in row.values()) + '|')
    return '\n'.join(lines) + '\n'
