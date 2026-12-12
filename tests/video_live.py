"""Isolated real video path, pause residency, and request-to-observed-present probes."""
import json, os, subprocess as sp, sys, time, uuid
from pathlib import Path
ROOT = Path(__file__).resolve().parents[1]

def run(mode, profile):
    work = ROOT/'target/check'/f'{mode}-{uuid.uuid4().hex[:10]}'
    work.mkdir(parents=True)
    pipe = r'\\.\pipe\lw-probe-' + work.name
    env = dict(os.environ, LITEWALL_CONFIG=str(work/'config.json'), LITEWALL_LOG=str(work/'daemon.log'), LITEWALL_PIPE=pipe)
    exe = ROOT/'target'/profile/'litewalld.exe'
    if mode=='caps':
        (work/'config.json').write_text(json.dumps({'monitor_fps':{'DISPLAY1':20,'DISPLAY2':60,'DISPLAY3':30}}))
    p = sp.Popen([exe,'--no-tray','--ignore-occlusion'],env=env)
    def cmd(command, **extra):
        end=time.monotonic()+6
        while True:
            try: f=open(pipe,'r+b',buffering=0); break
            except OSError:
                if p.poll() is not None or time.monotonic()>end: raise
                time.sleep(.003)
        with f:
            f.write((json.dumps(dict(cmd=command,**extra))+'\n').encode())
            buf=b''
            while not buf.endswith(b'\n'):
                part=f.read(4096)
                if not part: raise RuntimeError('IPC closed')
                buf+=part
            r=json.loads(buf)
            assert r['ok'],r
            return r
    def status():
        s=cmd('status'); assert s['pid']==p.pid and not s['session_locked']
        return s
    def vram():
        script=r'((Get-Counter "\GPU Process Memory(pid_%s_*)\Dedicated Usage" -ErrorAction Stop).CounterSamples | Measure-Object CookedValue -Sum).Sum/1MB' % p.pid
        return float(sp.check_output(['powershell.exe','-NoProfile','-Command',script]))
    def primary():return next(m for m in status()['monitors'] if m['primary'])
    rows=[]
    try:
        status()
        cmd('set',monitor='all' if mode=='caps' else 'primary',path=str(ROOT/'bench/media/h264_1440p60.mp4'))
        time.sleep(2)
        assert primary()['presents']>0
        if mode=='caps':
            a=status();t=time.perf_counter();time.sleep(5);b=status();dt=time.perf_counter()-t
            fps=[(n['presents']-m['presents'])/dt for m,n in zip(a['monitors'],b['monitors'])]
            print('fps',fps,b['monitors'][1]['content'],flush=True)
            assert 18<fps[0]<22 and 57<fps[1]<62 and 27<fps[2]<33
            return
        if mode=='direct':
            print(primary(),flush=True); assert 'direct NV12' in primary()['content'];return
        active=vram()
        for _ in range(3 if mode in ('baseline','final') else 1):
            cmd('pause'); a=primary()
            if mode=='still':
                cmd('snapshot',monitor='primary',out=str(work/'before.png'))
            time.sleep(5.5 if mode in ('baseline','final') else 1)
            paused=vram();b=primary();assert b['presents']==a['presents'] and not b['playing']
            if mode=='still':
                from PIL import Image
                cmd('snapshot',monitor='primary',out=str(work/'after.png'))
                with Image.open(work/'before.png') as before, Image.open(work/'after.png') as after:
                    assert before.convert('RGB').getbbox() and before.tobytes()==after.tobytes(), 'paused pixels changed'
                assert paused<50
            t=time.perf_counter();cmd('resume')
            while primary()['presents']==b['presents']:
                assert time.perf_counter()-t<10
                time.sleep(.001)
            latency=(time.perf_counter()-t)*1000
            if mode != 'baseline':
                assert 'decoder released' in b['content']
                delta=primary()['position_ms']-b['position_ms']
                assert -20 <= delta <= 150, f'resume delta {delta}ms'
            row=dict(active=active,paused=paused,resume_ms=latency,content=b['content'])
            print(row,flush=True);rows.append(row)
            (work/'result.json').write_text(json.dumps(rows))
            if mode=='trim': assert 'decoder released' in b['content'] and paused<50
            if mode=='bridge':
                samples=[latency]; cur=primary(); count=cur['presents']; start=t
                while time.perf_counter()-start<1:
                    cur=primary()
                    if cur['presents']>count:
                        samples.append((time.perf_counter()-start)*1000);count=cur['presents']
                    time.sleep(.002)
                gaps=[j-i for i,j in zip(samples,samples[1:])]
                max_gap=max(gaps,default=None)
                print('first second',len(samples),'max gap',max_gap,'ms',cur['content'])
                (work/'presents.json').write_text(json.dumps(samples))
                assert latency<60.21 and paused<50 and len(samples)>45 and max_gap is not None and max_gap<80
                assert 'direct NV12' in cur['content']
            time.sleep(2)
    finally:
        if p.poll() is None:
            try:cmd('quit');p.wait(5)
            finally:
                if p.poll() is None:p.kill();p.wait()
        print(work)
if __name__=='__main__':run(*sys.argv[1:])
