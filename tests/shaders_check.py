"""Run against a built LiteWall CLI with read-only access to the installed library."""
from pathlib import Path
import subprocess, sys, re
cli = Path(sys.argv[1]).resolve()
def invoke(*args):
    p = subprocess.run([cli, *args], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=True)
    return p.stdout.decode('utf-8', errors='replace')
stock = invoke('shaders')
print(stock, end='')
assert '48/48' in stock and not re.search(r'(warning|error) X\d+', stock)
for preset, effect in [('2559267316','water_caustics'), ('2956847316','audio_responsive_oscilloscope')]:
    text = invoke('smoke','--ids',preset,'--settle','0.2','--out','target/check/workshop')
    print(text, end='')
    assert 'ok=1 errors=0 panics=0' in text
    assert not any(effect in line and ('skipped' in line or 'warning X' in line) for line in text.splitlines())
    assert 'error X' not in text
