# Only address the existing isolated daemon. CLI `set` may spawn a replacement.
function Set-OwnedWallpaper([string]$monitor, [string]$path) {
    # Cold MF initialization may hold the render thread during a second assignment.
    $null = Query -timeoutMs 10000
    $prefix = '\\.\pipe\'
    if (!$env:LITEWALL_PIPE.StartsWith($prefix)) { throw 'Expected local test pipe' }
    $name = $env:LITEWALL_PIPE.Substring($prefix.Length)
    $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', $name, [IO.Pipes.PipeDirection]::InOut, [IO.Pipes.PipeOptions]::Asynchronous)
    try {
        $pipe.Connect(2000)
        if ($p.HasExited) { throw 'Owned daemon exited before assignment' }
        $request = @{cmd='set'; monitor=$monitor; path=$path} | ConvertTo-Json -Compress
        $data = [Text.Encoding]::UTF8.GetBytes($request + "`n")
        if (!$pipe.WriteAsync($data, 0, $data.Length).Wait(3000)) { throw 'Assignment write timeout' }
        $reader = [IO.StreamReader]::new($pipe, [Text.Encoding]::UTF8)
        $reply = $reader.ReadLineAsync()
        if (!$reply.Wait(30000)) { throw 'Assignment response timeout' }
        $result = $reply.Result | ConvertFrom-Json
        if (!$result.ok) { throw "Assignment failed: $($result.msg)" }
    } finally {
        $pipe.Dispose()
    }
}
