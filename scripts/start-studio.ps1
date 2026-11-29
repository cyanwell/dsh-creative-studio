#requires -Version 5.1
[CmdletBinding()]
param([ValidateRange(1, 65535)][int]$Port = 47321)
$ErrorActionPreference = 'Stop'
$studioRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$studioCore = Join-Path $studioRoot 'studio-server.exe'
$studioDesktop = Join-Path $studioRoot 'dsh-creative-studio.exe'
foreach ($studioExecutable in @($studioCore, $studioDesktop)) {
    if (-not (Test-Path -LiteralPath $studioExecutable -PathType Leaf)) {
        throw '工作台、Core 和启动器需要放在同一个文件夹中。'
    }
}
function Test-StudioCore {
    $response = $null
    $reader = $null
    try {
        $request = [System.Net.WebRequest]::Create(('http://127.0.0.1:{0}/' -f $Port))
        $request.Proxy = $null
        $request.Timeout = 1000
        $request.ReadWriteTimeout = 1000
        $request.AllowAutoRedirect = $false
        $response = $request.GetResponse()
        $reader = New-Object System.IO.StreamReader($response.GetResponseStream())
        $buffer = New-Object char[] 128
        $count = $reader.ReadBlock($buffer, 0, $buffer.Length)
        return ([string]::new($buffer, 0, $count) -ceq 'dsh-creative-studio Core API v1')
    } catch {
        return $false
    } finally {
        if ($reader) { $reader.Dispose() }
        if ($response) { $response.Dispose() }
    }
}
function Test-StudioPortOccupied {
    $connection = New-Object System.Net.Sockets.TcpClient
    try {
        $pending = $connection.BeginConnect([System.Net.IPAddress]::Loopback, $Port, $null, $null)
        if (-not $pending.AsyncWaitHandle.WaitOne(500)) { return $false }
        $connection.EndConnect($pending)
        return $true
    } catch {
        return $false
    } finally {
        $connection.Dispose()
    }
}
if (-not (Test-StudioCore)) {
    if (Test-StudioPortOccupied) { throw '工作台端口已被其他程序占用，请检查端口后重试。' }
    $env:CREATIVE_STUDIO_PORT = [string]$Port
    $studioProcess = Start-Process -FilePath $studioCore -WorkingDirectory $studioRoot -WindowStyle Hidden -PassThru
    $studioReady = $false
    for ($studioAttempt = 0; $studioAttempt -lt 50; $studioAttempt++) {
        if (Test-StudioCore) { $studioReady = $true; break }
        $studioProcess.Refresh()
        if ($studioProcess.HasExited) { break }
        Start-Sleep -Milliseconds 200
    }
    if (-not $studioReady -and -not (Test-StudioCore)) {
        throw '工作台服务未能启动，请运行 run-studio-server.cmd 查看具体原因。'
    }
}
$env:CREATIVE_STUDIO_PORT = [string]$Port
Start-Process -FilePath $studioDesktop -WorkingDirectory $studioRoot | Out-Null
