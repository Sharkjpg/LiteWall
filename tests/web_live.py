"""Live web-wallpaper probe: an isolated daemon shows a web wallpaper on display 1 and the
whole process tree (daemon + WebView2 children) is measured playing, paused and resumed.

usage: python tests/web_live.py <wallpaper dir | workshop:ID> [--secs N] [--profile release]
       [--budget-mb 50] [--fps N]
Prints one JSON summary line; exits 1 if a hard check fails.
"""
import json, os, subprocess as sp, sys, time, uuid
from pathlib import Path
import psutil

ROOT = Path(__file__).resolve().parents[1]
WORKSHOP = Path(r'G:\SteamLibrary\steamapps\workshop\content\431960')


def arg(name, default):
    return sys.argv[sys.argv.index(name) + 1] if name in sys.argv else default


def gpu_3d(pids, secs):
    """Average summed 3D-engine utilisation (%) of `pids` over `secs` seconds."""
    pat = '|'.join(f'pid_{p}_' for p in pids)
    script = (
        f'$s = Get-Counter "\\GPU Engine(*engtype_3D)\\Utilization Percentage" -SampleInterval 1 -MaxSamples {secs};'
        f'$v = foreach ($x in $s) {{ ($x.CounterSamples | Where-Object {{ $_.InstanceName -match "{pat}" }} | Measure-Object CookedValue -Sum).Sum }};'
        '($v | Measure-Object -Average).Average'
    )
    out = sp.run(['powershell', '-NoProfile', '-Command', script], capture_output=True, text=True).stdout.strip()
    try:
        return round(float(out or 0), 2)
    except ValueError:
        return None


def main():
    target = next((a for a in sys.argv[1:] if not a.startswith('--') and sys.argv[sys.argv.index(a) - 1] not in
                   ('--secs', '--profile', '--budget-mb', '--fps', '--warm', '--web-mb', '--monitors')), None)
    if not target:
        print(__doc__)
        return 2
    if target.startswith('workshop:'):
        target = str(WORKSHOP / target.split(':', 1)[1])
    secs = int(arg('--secs', '8'))
    profile = arg('--profile', 'release')
    budget = float(arg('--budget-mb', '50'))
    work = ROOT / 'target/check' / f'web-{uuid.uuid4().hex[:10]}'
    work.mkdir(parents=True)
    pipe = r'\\.\pipe\lw-web-' + work.name
    cfg = {'web_wallpapers': True}
    if '--web-mb' in sys.argv:
        cfg['web_memory_mb'] = int(arg('--web-mb', '50'))
    if '--fps' in sys.argv:
        cfg['fps_cap'] = int(arg('--fps', '0'))
    (work / 'config.json').write_text(json.dumps(cfg))
    env = dict(os.environ, LITEWALL_CONFIG=str(work / 'config.json'), LITEWALL_LOG=str(work / 'daemon.log'),
               LITEWALL_PIPE=pipe)
    p = sp.Popen([ROOT / 'target' / profile / 'litewalld.exe', '--no-tray', '--ignore-occlusion'], env=env)

    def cmd(command, **extra):
        end = time.monotonic() + 8
        while True:
            try:
                f = open(pipe, 'r+b', buffering=0)
                break
            except OSError:
                if p.poll() is not None or time.monotonic() > end:
                    raise
                time.sleep(.01)
        with f:
            f.write((json.dumps(dict(cmd=command, **extra)) + '\n').encode())
            buf = b''
            while not buf.endswith(b'\n'):
                part = f.read(65536)
                if not part:
                    raise RuntimeError('IPC closed')
                buf += part
            return json.loads(buf)

    def tree():
        try:
            root = psutil.Process(p.pid)
            return [root] + root.children(recursive=True)
        except psutil.Error:
            return []

    def measure(label, secs):
        procs = tree()
        t0 = {q.pid: sum(q.cpu_times()[:2]) for q in procs}
        w0 = time.monotonic()
        gpu = gpu_3d([q.pid for q in procs], secs)
        wall = time.monotonic() - w0
        cpu = 0.0
        per = {}
        for i, q in enumerate(procs):
            try:
                d = sum(q.cpu_times()[:2]) - t0[q.pid]
                cpu += d
                t = 'daemon' if i == 0 else next((c.split('=', 1)[1] for c in q.cmdline() if c.startswith('--type=')), 'browser')
                per[t] = round(per.get(t, 0) + 100 * d / wall, 2)
            except psutil.Error:
                pass
        st = cmd('status')
        web = st.get('web') or {}
        own = st['private_mb']
        daemon_ws = st['working_set_mb']
        r = {
            'phase': label,
            'web_procs': web.get('processes'),
            'web_mem_mb': round(web.get('private_working_set_mb', 0), 1),
            'web_commit_mb': round(web.get('commit_mb', 0), 1),
            'daemon_private_mb': round(own, 1),
            'daemon_ws_mb': round(daemon_ws, 1),
            # Task Manager "Memory" for every LiteWall process (daemon private WS ~ private).
            'total_mem_mb': round(web.get('private_working_set_mb', 0) + web.get('daemon_private_working_set_mb', min(own, daemon_ws)), 1),
            'trims': web.get('trims'),
            'cpu_pct_of_machine': round(100 * cpu / wall / psutil.cpu_count(), 2),
            'cpu_pct_of_core': round(100 * cpu / wall, 2),
            'gpu_3d_pct': gpu,
        }
        kinds = {}
        for q in procs[1:]:
            try:
                t = next((c.split('=', 1)[1] for c in q.cmdline() if c.startswith('--type=')), 'browser')
                if '--utility-sub-type' in ' '.join(q.cmdline()):
                    t += ':' + next(c.split('=', 1)[1].split('.')[-1] for c in q.cmdline() if c.startswith('--utility-sub-type='))
                kinds[t] = round(kinds.get(t, 0) + q.memory_full_info().uss / 1048576, 1)
            except psutil.Error:
                pass
        r['uss_by_type'] = kinds
        r['cpu_by_type'] = per
        print(json.dumps(r), flush=True)
        return r

    fails = []
    import threading
    peak = {'mb': 0.0, 'stop': False, 'phase': 'load', 'by_phase': {}}

    def sampler():
        while not peak['stop']:
            tot = 0.0
            parts = []
            for q in tree():
                try:
                    u = q.memory_full_info().uss / 1048576
                    tot += u
                    parts.append((q.pid, round(u, 1)))
                except psutil.Error:
                    pass
            ph = peak['phase']
            if tot > peak['by_phase'].get(ph, 0):
                peak.setdefault('parts', {})[ph] = parts
            peak['by_phase'][ph] = round(max(peak['by_phase'].get(ph, 0), tot), 1)
            time.sleep(0.5)

    threading.Thread(target=sampler, daemon=True).start()
    try:
        r = cmd('set', monitor=arg('--monitors', '1'), path=target)
        if not r.get('ok'):
            print('set failed:', r)
            return 1
        # Wait for the page to come up and settle.
        time.sleep(float(arg('--warm', '6')))
        st = cmd('status')
        mon = st['monitors'][0]
        print('content:', mon.get('content') or mon, flush=True)
        if mon.get('error'):
            fails.append(f"error: {mon['error']}")
        peak['phase'] = 'playing'
        play = measure('playing', secs)
        cmd('pause')
        peak['phase'] = 'pausing'
        time.sleep(3)
        peak['phase'] = 'paused'
        paused = measure('paused', min(secs, 5))
        cmd('resume')
        peak['phase'] = 'resumed'
        time.sleep(2)
        resumed = measure('resumed', min(secs, 5))
        peak['stop'] = True
        print('PEAK', json.dumps(peak['by_phase']), 'daemon', p.pid, json.dumps(peak.get('parts', {})))
        steady = {k: v for k, v in peak['by_phase'].items() if k != 'load'}
        if max(steady.values()) > budget:
            fails.append(f'peak {max(steady.values())} MB > {budget} MB ({steady})')
        if not play['web_procs']:
            fails.append('no WebView2 processes')
        web_paused_cpu = sum(v for k, v in paused['cpu_by_type'].items() if k != 'daemon')
        if web_paused_cpu > 1.0:
            fails.append(f"paused web CPU {web_paused_cpu}% of a core")
        if resumed['cpu_pct_of_core'] < 0.05 and play['cpu_pct_of_core'] > 0.5:
            fails.append('did not resume')
    finally:
        try:
            cmd('quit')
        except Exception:
            pass
        try:
            p.wait(10)
        except sp.TimeoutExpired:
            p.kill()
        time.sleep(1)
        print('log:', work / 'daemon.log')
    print('RESULT', 'PASS' if not fails else 'FAIL', fails)
    return 1 if fails else 0


if __name__ == '__main__':
    sys.exit(main())
