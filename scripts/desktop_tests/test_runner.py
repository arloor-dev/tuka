"""No GUI, SSH, Cargo or third-party dependencies. Run with unittest discover."""
import contextlib
import io
import json
import os
from pathlib import Path
import runpy
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))
import metrics
from suites import EnvironmentMismatch, plan, replay_env, terminal_profiles, validate

cli = runpy.run_path(str(HERE.parent / 'test-desktop.py'))
parse = cli['parse']


class Matrix(unittest.TestCase):
    def test_mac_awake_for_worker_lifetime(self):
        command = cli['WORKERS']['macos'].split()
        self.assertEqual(['/usr/bin/caffeinate', '-diu', 'python3'], command[:3])
        self.assertEqual('scripts/desktop_tests/worker.py', command[-1])
        self.assertNotIn('caffeinate', cli['WORKERS']['windows'])

    def test_session_run_requires_native_marker(self):
        args = parse('regression --suite session-runs stream terminal'.split())
        for platform in ('macos', 'windows'):
            self.assertEqual(['session-runs', 'stream', 'terminal'], plan(args, platform))
        self.assertEqual('session-runs', replay_env('session-runs')['TUKA_BENCH_VERIFY'])
        with self.assertRaises(AssertionError):
            validate('session-runs', 0, 'PASS: workspace')
        validate('session-runs', 0, 'PASS: native shared queue paused and edited')

    def test_async_client_requires_task_cancellation(self):
        args = parse('regression --suite async-client session-runs'.split())
        self.assertEqual(['async-client', 'session-runs'], plan(args, 'windows'))
        self.assertNotIn('async-client', plan(parse(['regression']), 'windows'))
        self.assertEqual('async-client', replay_env('async-client')['TUKA_BENCH_VERIFY'])
        output = 'PASS: native task card opened fixture stdout'
        with self.assertRaises(AssertionError):
            validate('async-client', 0, output)
        validate('async-client', 0, output + ' and confirmed cancellation')

    def test_windows_tunnel_preserves_the_android_handoff(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'handoff'
            original = dict(port=63253, token='fixture')
            path.write_text(json.dumps(original))
            copied = []

            def copy(command, **kwargs):
                self.assertEqual(command[0], 'scp')
                copied.append(json.loads(Path(command[-2]).read_text()))

            with patch.dict(os.environ, TUKA_RUN_HANDOFF=str(path)), \
                    patch('subprocess.check_output', return_value=b'51122\r\n'), \
                    patch('subprocess.run', side_effect=copy), \
                    cli['tunnel']('windows', 'test', [], ['session-runs']) as forwarding:
                self.assertEqual(forwarding[-1], '127.0.0.1:51122:127.0.0.1:63253')
                self.assertEqual(copied, [dict(original, port=51122)])
                self.assertEqual(json.loads(path.read_text()), original)

    def test_smoke(self):
        args = parse(['smoke'])
        self.assertEqual('all', args.platform)
        self.assertEqual(['driver', 'workspace'], plan(args, 'macos'))

    def test_local_pty_is_opt_in(self):
        args = parse('regression --platform macos --local-macmini --suite terminal-pty'.split())
        self.assertEqual(['terminal-pty'], plan(args, 'macos'))
        self.assertNotIn('terminal-pty', plan(parse(['full']), 'macos'))
        for flags in ('--local-macmini', '--suite terminal-pty', '--platform windows --suite terminal-pty'):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                parse(['regression', *flags.split()])

    def test_select(self):
        args = parse(['regression', '--suite', 'selection', 'accessibility', 'selection'])
        for platform, last in [('macos', 'ax'), ('windows', 'uia')]:
            self.assertEqual(['panes', 'cross', 'edges', last], plan(args, platform))

    def test_full(self):
        args = parse(['full'])
        self.assertEqual(40, len(args.baseline))
        self.assertEqual(['idle', 'soak'], plan(args, 'windows')[-2:])
        self.assertIn('build', plan(args, 'macos'))

    def test_reject_unsafe_or_misleading_modes(self):
        for argv in ['full --quick', 'soak --quick', 'smoke --baseline HEAD', 'smoke --suite unit',
                     'performance --scenes S10', 'performance --scenes S11', 'full --scenes idle']:
            with self.subTest(argv=argv), contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                parse(argv.split())

    def test_package_scope(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'snapshot.tar.gz'
            cli['package'](path, {'baseline': parse(['performance']).baseline})
            with tarfile.open(path) as archive:
                names = archive.getnames()
                for v in ('candidate', 'baseline'):
                    self.assertIn(v + '/desktop/Cargo.lock', names)
                    self.assertIn(v + '/desktop/src/main.rs', names)
                for name in cli['MAC_CLIENT']:
                    self.assertIn('candidate/' + name, names)
                self.assertFalse(any('/credentials/prebuilt/' in p for p in names))
                self.assertTrue(all(m.isfile() for m in archive))
                self.assertFalse(any('.env' in p or '/target/' in p for p in names))
        for name in ['desktop/target/debug/tuka', 'desktop/assets/api.key', 'desktop/src/dev.env',
                     'daemon/config.go', 'desktop/local.properties']:
            self.assertFalse(cli['source'](name))


class Replay(unittest.TestCase):
    def test_build_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'candidate-bin'
            path.write_bytes(b'abc')
            digest = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'
            self.assertEqual(digest, metrics.verify_binary(path, digest))
            path.write_bytes(b'abd')
            with self.assertRaises(ValueError):
                metrics.verify_binary(path, digest)

    def test_terminal(self):
        self.assertEqual(['terminal'], plan(parse(['regression', '--suite', 'terminal']), 'windows'))
        env = replay_env('terminal')
        self.assertEqual(('S6', '1', 'terminal'), tuple(env['TUKA_BENCH_' + k] for k in ('SCENE', 'WORKSPACE', 'VERIFY')))
        marker = ('PASS: terminal, focus, workspace, staging, quote, cleanup\n'
                  'terminal-hidden: renders=0\nterminal-paint: n=11 ns=10/20/23\n'
                  'terminal-runs: rebuilt=211\nterminal-ui: images=1000 n=150 wait_us=2/45/200')
        counts = '\nterminal: 100000 lines in 232ms, grid renders=11, workspace renders=9, timeline renders=0'
        validate('terminal', 0, marker + counts)
        for bad in ('renders=0', 'n=11', '10/20/23', 'rebuilt=211', 'images=1000'):
            with self.assertRaises(AssertionError):
                validate('terminal', 0, marker.replace(bad, '') + counts)
        with self.assertRaises(AssertionError):
            validate('terminal', 0, marker + counts, macos=True)
        validate('terminal', 0, marker + counts + '\nPASS: terminal AX grid, panel and controls', macos=True)
        with self.assertRaises(AssertionError):
            validate('terminal', 0, marker + counts.replace('renders=11', 'renders=0'))
        with self.assertRaises(RuntimeError):
            validate('terminal', 1, marker)
        with self.assertRaises(AssertionError):
            validate('terminal', 0, 'PASS: wheel, stream anchor, scrollbar, jump')

    def test_terminal_profiles(self):
        lines = ['terminal-lifecycle: sessions=100 remaining=0',
                 'terminal-contention: images=1000 n=1500 wait_us=0/200/3000']
        for cols, rows in [(96, 20), (200, 60)]:
            for case in ('edit', 'cursor', 'idle'):
                lines.append(f'terminal-profile: {cols}x{rows} {case} n=1000 ns=1/2/3 '
                             f'converted={cols * 1000 if case == "edit" else 0}')
        text = '\n'.join(lines)
        self.assertEqual(6, len(terminal_profiles(text)['snapshot_ns']))
        for bad in [text.replace(line, '') for line in lines] + [
                text.replace('1/2/3', '3/2/1'), text.replace('n=1000', 'n=999'),
                text.replace('200000', '12000000'), text.replace('converted=0', 'converted=200')]:
            with self.assertRaises(AssertionError):
                terminal_profiles(bad)

    def test_real_pty_needs_every_stage(self):
        for case, stages in [('pty-input', 'routing preview keys paste quote clipboard quote-limits '
                              'divider-true divider-false sources replaced groups cmd-w closed'),
                             ('pty-window', 'restored cancelled reaped pty-window'),
                             ('pty-tray', 'restored cancelled reaped pty-tray')]:
            log = '\n'.join('PASS: PTY ' + s for s in stages.split())
            if case == 'pty-input':
                log += '\nterminal-input-paint: n=200 us=1000/2000/3000'
            validate(case, 0, log)
            for bad in [log.replace(line, '') for line in log.splitlines()] + [
                    log + '\nterminal shutdown deadline exceeded']:
                with self.assertRaises(AssertionError):
                    validate(case, 0, bad)

    def test_presence_flags(self):
        self.assertNotIn('TUKA_BENCH_WORKSPACE', replay_env('panes'))
        self.assertNotIn('TUKA_BENCH_AX', replay_env('workspace'))
        self.assertEqual('1', replay_env('ax')['TUKA_BENCH_AX'])
        self.assertEqual('S11', replay_env('table')['TUKA_BENCH_SCENE'])
        self.assertEqual('1', replay_env('cross')['TUKA_BENCH_VERIFY'])

    def test_markers_and_exit(self):
        text = ('PASS: wheel, stream anchor, scrollbar, jump. AX=true\n'
                'PASS: final, done, session replay; follow=true, reading=None\n'
                'PASS: final, done, session replay; follow=false, reading=Some\n')
        validate('workspace', 0, text)
        validate('ax', 0, text + 'PASS: AX code, table and full response copy callbacks')
        with self.assertRaises(AssertionError):
            validate('ax', 0, text)
        with self.assertRaises(AssertionError):
            validate('workspace', 0, text.replace('false', 'true'))
        with self.assertRaises(RuntimeError):
            validate('workspace', -6, text)
        with self.assertRaises(EnvironmentMismatch):
            validate('ax', 2, 'requires a foreground window')
        with self.assertRaises(RuntimeError):
            validate('ax', -6, 'missing tuka.top-chrome at stage 0')


def sample(**changes):
    row = dict(renderer='virtual', size='980x951', turns=173, display_before='60Hz', display_after='60Hz',
               hidden_s=0, inactive_s=0, ax=False, cpu=10, draw95=2, draw99=4, latency95=12,
               first_ms=15, duration=40, max_paint_gap=20, distance=100, fps=60, rss_mb=50,
               footprint_mb=None, idle=3, cpu_5_15=.25, paints_5_15=20)
    return dict(row, **changes)


class Performance(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.out = Path(tmp.name)
        self.config = dict(baseline='a', quick=False)

    def test_retry_whole_pair_and_alternate(self):
        calls = []

        def measure(scene, version, rep, name):
            calls.append(version[0])
            return sample(inactive_s=.051 if len(calls) == 2 else 0)

        result = metrics.compare('S3', self.config, measure, self.out)
        self.assertEqual('bcbccbbccbbc', ''.join(calls))
        self.assertEqual('invalid', result['attempts'][0]['status'])
        self.assertEqual(5, result['count'])
        self.assertEqual([], result['failures'])

    def test_bad_environment(self):
        for changes in [dict(display_after='120Hz'), dict(hidden_s=.01), dict(excluded_reason='idle focus')]:
            with self.assertRaises(EnvironmentMismatch):
                metrics.conditions(sample(**changes))
        with self.assertRaises(EnvironmentMismatch):
            metrics.compare('idle', self.config, lambda s, v, r, n: sample(ax=v == 'candidate'), self.out)
        self.assertEqual(3, len(json.loads((self.out / 'idle-attempts.json').read_text())))

    def test_crash_never_retried(self):
        def crash(*args):
            raise RuntimeError('panic')
        with self.assertRaises(RuntimeError):
            metrics.compare('S3', self.config, crash, self.out)
        attempts = json.loads((self.out / 'S3-attempts.json').read_text())
        self.assertEqual(['failed'], [a['status'] for a in attempts])

    def test_gate_and_transition(self):
        def measure(scene, version, rep, name):
            if version == 'baseline':
                return sample()
            return sample(idle=12, cpu_5_15=.55, draw95=9, cpu=35, distance=97,
                          max_paint_gap=500 if rep == 1 else 20)
        result = metrics.compare('idle', self.config, measure, self.out)
        failures = result['failures']
        self.assertIn('candidate: paint gap >= 500ms', failures)
        self.assertIn('draw95 regression > 10%', failures)
        self.assertIn('cpu > 30', failures)
        self.assertIn('distance mismatch > 2%', failures)
        self.assertIn('steady idle regression > 0.2pp', failures)
        self.assertIn('cpu_5_15 > 0.5', failures)
        self.assertNotIn('idle > 0.5', failures)

    def test_quick_not_formal(self):
        self.config['quick'] = True
        result = metrics.compare('S3', self.config, lambda *args: sample(duration=4, cpu=70), self.out)
        self.assertEqual(1, result['count'])
        self.assertFalse(result['failures'])
        with self.assertRaises(ValueError):
            metrics.summarize([sample(duration=4)], 'S3', False)
        with self.assertRaises(ValueError):
            metrics.summarize([sample(latency95=None)], 'S3', False)

    def test_diagnostic_report_discloses_conditions(self):
        cfg = dict(self.config, head='a', dirty=False, level='performance', quick=True)
        result = metrics.compare('idle', cfg, lambda *args: sample(duration=4), self.out)
        case = dict(name='idle', result=result, status='passed', seconds=10)
        report = dict(config=cfg, platform='macos', status='diagnostic', cases=[case], failed=[])
        text = metrics.markdown(report)
        for label in ('A/A check', 'Diagnostic only', 'AX=False', '60Hz', 'cpu_5_15', '0.000 pp'):
            self.assertIn(label, text)

    def test_no_mixed_conditions_across_pairs(self):
        def measure(scene, version, rep, name):
            return sample(ax=rep > 1)
        with self.assertRaises(EnvironmentMismatch):
            metrics.compare('S3', self.config, measure, self.out)
        attempts = json.loads((self.out / 'S3-attempts.json').read_text())
        self.assertEqual(['included', 'invalid', 'invalid', 'invalid'], [a['status'] for a in attempts])

    def test_soak_memory(self):
        row = sample(cache_samples=[[i, i / 10, i] for i in range(1, 61)],
                     samples=[[60*i, 0, 10*2**20, 7*2**20, .25] for i in range(10)],
                     system_memory=[dict(seconds=i*60+15, private_ws=5*2**20,
                                         gpu_shared=2**20, gpu_dedicated=3*2**20) for i in range(10)])
        self.assertEqual(5, metrics.memory_summary(row)[-1]['private_ws'])
        row['footprint_mb'] = 7
        minutes = metrics.memory_summary(row)
        self.assertEqual(7, minutes[-1]['footprint'])
        self.assertEqual(60, minutes[-1]['loads'])
        row['cache_samples'].pop()
        with self.assertRaises(ValueError):
            metrics.memory_summary(row)
