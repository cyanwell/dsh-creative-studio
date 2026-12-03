#requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateSet('All', 'Source', 'Binary')][string]$PackageType = 'All',
    [string]$OutputDirectory,
    [string]$ServerExe,
    [string]$DesktopExe,
    [ValidateRange(1, 65535)][int]$ServerPort = 47321,
    [switch]$RequireLicense,
    [string]$RepositoryRoot
)
if (-not $RepositoryRoot) { $RepositoryRoot = Join-Path $PSScriptRoot '..' }
$ErrorActionPreference = 'Stop'
try { Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop } catch { throw 'Required .NET System.IO.Compression support could not be loaded.' }
$script:GitPath = $null
$script:RepoRoot = $null

function Get-GitExecutable {
    $known = Join-Path $env:LOCALAPPDATA 'Programs\Git\cmd\git.exe'
    if (Test-Path -LiteralPath $known -PathType Leaf) { return $known }
    $command = Get-Command git.exe -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    throw 'git.exe was not found. Install Git or add it to PATH.'
}
function Assert-GitArguments {
    param([string[]]$GitArguments)
    if (-not $GitArguments -or $GitArguments.Count -eq 0) { throw 'Git command arguments failed strict validation.' }
    foreach ($argument in $GitArguments) {
        if ($null -eq $argument -or $argument -notmatch '^[A-Za-z0-9._%+=:/-]+$') { throw 'Git command arguments failed strict validation.' }
    }
    $joined = [string]::Join(' ', $GitArguments)
    $fixedCommands = @(
        'rev-parse --show-toplevel',
        'rev-parse --verify HEAD',
        'ls-tree -r -l -z --full-tree HEAD',
        'diff --name-only -z --no-ext-diff HEAD --',
        'ls-files --others --exclude-standard -z',
        'ls-files -z',
        'show -s --format=%ct HEAD'
    )
    if ($fixedCommands -contains $joined) { return }
    if ($GitArguments.Count -eq 3 -and $GitArguments[0] -eq 'cat-file' -and $GitArguments[1] -eq 'blob' -and $GitArguments[2] -match '^(?:[0-9a-f]{40}|[0-9a-f]{64})$') { return }
    throw 'Git command arguments failed strict validation.'
}
function Invoke-GitRaw {
    param([string[]]$GitArguments)
    Assert-GitArguments -GitArguments $GitArguments
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = $script:GitPath
    $start.WorkingDirectory = $script:RepoRoot
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.Arguments = [string]::Join(' ', $GitArguments)
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $start
    if (-not $process.Start()) { throw 'Could not start Git.' }
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $memory = New-Object System.IO.MemoryStream
    $process.StandardOutput.BaseStream.CopyTo($memory)
    $process.WaitForExit()
    $null = $stderrTask.GetAwaiter().GetResult()
    if ($process.ExitCode -ne 0) {
        $memory.Dispose()
        $process.Dispose()
        throw ('Git command failed: git ' + $GitArguments[0])
    }
    $bytes = $memory.ToArray()
    $memory.Dispose()
    $process.Dispose()
    return ,$bytes
}
function Invoke-GitText {
    param([string[]]$GitArguments)
    $bytes = Invoke-GitRaw -GitArguments $GitArguments
    try { return [System.Text.UTF8Encoding]::new($false, $true).GetString($bytes) }
    catch { throw 'Git returned output that is not valid UTF-8.' }
}
function Split-NulList {
    param([string]$Value)
    return @([regex]::Split($Value, '\x00') | Where-Object { $_.Length -gt 0 })
}
function Get-PathExtension {
    param([string]$Path)
    return [System.IO.Path]::GetExtension($Path).ToLowerInvariant()
}
function Test-ExcludedPath {
    param([string]$Path)
    $normalized = $Path.Replace('\', '/').TrimStart('/')
    $lower = $normalized.ToLowerInvariant()
    $segments = @($lower.Split('/', [System.StringSplitOptions]::RemoveEmptyEntries))
    $blockedSegments = @('.git', '.svn', '.hg', 'target', 'node_modules', 'dist', 'build', 'release-artifacts', 'data', 'local-data', 'prompt-data', 'characters', 'character', 'personas', 'persona', 'portraits', 'character-assets', 'legacy', 'old', 'archive', 'archives', 'backup', 'backups', 'runtime', 'state', 'logs', 'cache', 'tmp', 'temp', 'output', 'outputs', 'secrets', 'credentials')
    foreach ($segment in $segments) { if ($blockedSegments -contains $segment) { return $true } }
    if ($lower.StartsWith('apps/studio-server/apps/')) { return $true }
    $leaf = [System.IO.Path]::GetFileName($lower)
    if ($leaf -in @('tags_cn.json', 'chars_app.json', 'chars_extra.json', 'styles.json')) { return $true }
    if ($leaf -eq '.env' -or ($leaf.StartsWith('.env.') -and $leaf -ne '.env.example')) { return $true }
    if ($leaf -match '^(id_rsa|id_ed25519|credentials(\..+)?|secrets(\..+)?)$') { return $true }
    if ((Get-PathExtension $lower) -in @('.pem', '.key', '.pfx', '.p12', '.sqlite', '.sqlite3', '.db', '.log')) { return $true }
    if ($segments -contains 'assets' -and $segments -contains 'prompt-workbench') { return $true }
    if ($lower -match '(^|/)(old|legacy|backup|archive)[-_ .]') { return $true }
    return $false
}
function Test-SourceTextPath {
    param([string]$Path)
    if (Test-ExcludedPath $Path) { return $false }
    $extension = Get-PathExtension $Path
    $allowed = @('.rs', '.toml', '.lock', '.md', '.txt', '.json', '.js', '.mjs', '.cjs', '.ts', '.tsx', '.jsx', '.yml', '.yaml', '.html', '.css', '.svg', '.xml', '.sql', '.sh', '.ps1', '.properties')
    if ([System.IO.Path]::GetFileName($Path) -match '^(?i:LICENSE|COPYING)(\..+)?$') { return $true }
    if ($Path -match '(^|/)\.gitignore$' -or $Path -match '(^|/)\.gitattributes$' -or $Path -match '(^|/)\.editorconfig$') { return $true }
    return ($allowed -contains $extension)
}
function Write-PathReport {
    param([string]$Label, [string[]]$Paths)
    $unique = @($Paths | Sort-Object -Unique)
    if ($unique.Count -eq 0) { return }
    [Console]::WriteLine(('{0} ({1})' -f $Label, $unique.Count))
    foreach ($path in $unique) { [Console]::WriteLine(('  ' + $path)) }
}
function Get-HeadFiles {
    $raw = Invoke-GitRaw -GitArguments @('ls-tree', '-r', '-l', '-z', '--full-tree', 'HEAD')
    $text = [System.Text.UTF8Encoding]::new($false, $true).GetString($raw)
    $files = [System.Collections.Generic.List[object]]::new()
    foreach ($entry in (Split-NulList $text)) {
        $tab = $entry.IndexOf([char]9)
        if ($tab -lt 0) { throw 'Git tree entry could not be parsed.' }
        $meta = $entry.Substring(0, $tab).Split(' ', [System.StringSplitOptions]::RemoveEmptyEntries)
        if ($meta.Count -lt 4 -or $meta[1] -ne 'blob') { continue }
        $files.Add([pscustomobject]@{ Mode = $meta[0]; ObjectId = $meta[2]; Size = [int64]$meta[3]; Path = $entry.Substring($tab + 1) })
    }
    return $files
}
function Get-IndexPaths {
    $raw = Invoke-GitRaw -GitArguments @('ls-files', '-z')
    try { $text = [System.Text.UTF8Encoding]::new($false, $true).GetString($raw) }
    catch { throw 'Git index paths are not valid UTF-8.' }
    return (Split-NulList $text)
}
function Get-BlobBytes {
    param([string]$ObjectId)
    return ,(Invoke-GitRaw -GitArguments @('cat-file', 'blob', $ObjectId))
}
function Test-SuspectedCredential {
    param([string]$Text)
    $patterns = @(
        '-----BEGIN(?: [A-Z0-9]+)* PRIVATE KEY-----',
        '\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{20,}|AKIA[0-9A-Z]{16})\b',
        '(?im)\b(?:api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|password|passwd|secret[_-]?key)\b["'']?\s*[:=]\s*(?:"(?!YOUR_|REPLACE_|CHANGE_ME|CHANGEME|EXAMPLE|PLACEHOLDER|<)[^"]{8,}"|''(?!YOUR_|REPLACE_|CHANGE_ME|CHANGEME|EXAMPLE|PLACEHOLDER|<)[^'']{8,}'')',
        '(?im)\bBearer\s+[A-Za-z0-9._~+/-]{24,}'
    )
    foreach ($pattern in $patterns) { if ([System.Text.RegularExpressions.Regex]::IsMatch($Text, $pattern)) { return $true } }
    return $false
}
function Get-ReleaseDirtyPaths {
    $paths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $diff = Invoke-GitText -GitArguments @('diff', '--name-only', '-z', '--no-ext-diff', 'HEAD', '--')
    foreach ($path in (Split-NulList $diff)) { if (Test-SourceTextPath $path) { [void]$paths.Add($path) } }
    $untracked = Invoke-GitText -GitArguments @('ls-files', '--others', '--exclude-standard', '-z')
    foreach ($path in (Split-NulList $untracked)) { if (Test-SourceTextPath $path) { [void]$paths.Add($path) } }
    return @($paths)
}
function Test-Amd64Pe {
    param([string]$Path)
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        if ($stream.Length -lt 0x40) { return $false }
        $reader = [System.IO.BinaryReader]::new($stream)
        if ($reader.ReadUInt16() -ne 0x5A4D) { return $false }
        $stream.Position = 0x3c
        $peOffset = $reader.ReadInt32()
        if ($peOffset -lt 0x40 -or $peOffset -gt ($stream.Length - 24)) { return $false }
        $stream.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x00004550) { return $false }
        $machine = $reader.ReadUInt16()
        $stream.Position = $peOffset + 4 + 18
        $characteristics = $reader.ReadUInt16()
        return ($machine -eq 0x8664 -and ($characteristics -band 0x2000) -eq 0)
    }
    finally { $stream.Dispose() }
}
function Resolve-Executable {
    param([string]$Provided, [string]$Name)
    if ($Provided) {
        $candidate = if ([System.IO.Path]::IsPathRooted($Provided)) { $Provided } else { Join-Path $script:RepoRoot $Provided }
        if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) { throw ('Executable not found: ' + $Name) }
        return (Resolve-Path -LiteralPath $candidate).Path
    }
    # ★ 跟随 CARGO_TARGET_DIR。
    #
    #   2026-12-01 把 target 移出了仓库根：`51-形象` 这一层关了 ACL 继承，
    #   rustc 的子进程不继承权限，构建会报「拒绝访问 (os error 5)」。
    #   于是 target 落在 _work/studio-target。
    #
    #   打包脚本原来只认 RepoRoot/target/*，于是「文件明明在，脚本说找不到」——
    #   报错文案还是「pass -ServerExe」，看着像参数问题，实际是路径约定变了。
    #   这里把环境变量也算进候选，脚本就跟着构建走，不用改死路径。
    $targetRoots = @(Join-Path $script:RepoRoot 'target')
    if ($env:CARGO_TARGET_DIR) { $targetRoots += $env:CARGO_TARGET_DIR }
    $candidates = @()
    foreach ($root in $targetRoots) {
        foreach ($triple in @('x86_64-pc-windows-msvc', 'x86_64-pc-windows-gnu')) {
            $candidates += (Join-Path $root ($triple + '/release/' + $Name))
        }
        $candidates += (Join-Path $root ('release/' + $Name))
    }
    foreach ($candidate in $candidates) { if (Test-Path -LiteralPath $candidate -PathType Leaf) { return (Resolve-Path -LiteralPath $candidate).Path } }
    $parameter = if ($Name -eq 'studio-server.exe') { 'ServerExe' } else { 'DesktopExe' }
    throw ('Executable not found; pass -' + $parameter + ' or build the Windows x64 release binary.')
}
function Get-CommitTimestamp {
    $value = (Invoke-GitText -GitArguments @('show', '-s', '--format=%ct', 'HEAD')).Trim()
    $date = [DateTimeOffset]::FromUnixTimeSeconds([int64]$value)
    if ($date.Year -lt 1980) { return [DateTimeOffset]::new(1980, 1, 1, 0, 0, 0, [TimeSpan]::Zero) }
    if ($date.Year -gt 2107) { return [DateTimeOffset]::new(2107, 12, 31, 23, 59, 58, [TimeSpan]::Zero) }
    return $date
}
function Add-ZipBytes {
    param([System.IO.Compression.ZipArchive]$Archive, [string]$Name, [byte[]]$Bytes, [DateTimeOffset]$Timestamp)
    $entry = $Archive.CreateEntry($Name, [System.IO.Compression.CompressionLevel]::Optimal)
    $entry.LastWriteTime = $Timestamp
    $stream = $entry.Open()
    try { $stream.Write($Bytes, 0, $Bytes.Length) } finally { $stream.Dispose() }
}
function Add-ZipFile {
    param([System.IO.Compression.ZipArchive]$Archive, [string]$Name, [string]$Path, [DateTimeOffset]$Timestamp)
    $entry = $Archive.CreateEntry($Name, [System.IO.Compression.CompressionLevel]::Optimal)
    $entry.LastWriteTime = $Timestamp
    $sourceStream = [System.IO.File]::OpenRead($Path)
    $outputStream = $entry.Open()
    try { $sourceStream.CopyTo($outputStream) } finally { $outputStream.Dispose(); $sourceStream.Dispose() }
}
function New-ZipFile {
    param([string]$Path, [scriptblock]$Build)
    $file = [System.IO.File]::Open($Path, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($file, [System.IO.Compression.ZipArchiveMode]::Create, $false, [System.Text.UTF8Encoding]::new($false))
        try { & $Build $archive } finally { $archive.Dispose() }
    }
    finally { $file.Dispose() }
}

try {
    $script:GitPath = Get-GitExecutable
    $script:RepoRoot = (Resolve-Path -LiteralPath $RepositoryRoot).Path
    $rootResult = (Invoke-GitText -GitArguments @('rev-parse', '--show-toplevel')).Trim()
    if (-not $rootResult) { throw 'The requested directory is not a Git work tree.' }
    $script:RepoRoot = [System.IO.Path]::GetFullPath($rootResult)
    $commit = (Invoke-GitText -GitArguments @('rev-parse', '--verify', 'HEAD')).Trim()
    if (-not $commit) { throw 'Git HEAD is missing; commit the release source before packaging.' }
    $shortCommit = $commit.Substring(0, [Math]::Min(12, $commit.Length))
    $files = @(Get-HeadFiles)
    if ($files.Count -eq 0) { throw 'Git HEAD contains no files.' }
    $excludedTrackedPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($path in (Get-IndexPaths)) { if (Test-ExcludedPath $path) { [void]$excludedTrackedPaths.Add($path) } }
    foreach ($file in $files) { if (Test-ExcludedPath $file.Path) { [void]$excludedTrackedPaths.Add($file.Path) } }
    if ($excludedTrackedPaths.Count -gt 0) {
        Write-PathReport -Label 'Git index or HEAD contains excluded paths (content is never printed)' -Paths @($excludedTrackedPaths)
        throw 'Tracked excluded paths must be removed before packaging.'
    }
    $dirtyPaths = @(Get-ReleaseDirtyPaths)
    if ($dirtyPaths.Count -gt 0) {
        Write-PathReport -Label 'Uncommitted release-source paths' -Paths $dirtyPaths
        throw 'Release-source changes must be committed before packaging from Git HEAD.'
    }
    foreach ($requiredPath in @('Cargo.toml', 'Cargo.lock', 'apps/studio-server/Cargo.toml', 'apps/studio-desktop/Cargo.toml')) {
        if (-not ($files | Where-Object { $_.Path -ceq $requiredPath })) { throw ('Required source file is missing from HEAD: ' + $requiredPath) }
    }
    $included = [System.Collections.Generic.List[object]]::new()
    $problems = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $contentByObject = @{}
    $licenseFiles = @()
    foreach ($file in $files) {
        if (Test-ExcludedPath $file.Path) { continue }
        if (-not (Test-SourceTextPath $file.Path)) { continue }
        if ($file.Path.StartsWith('/') -or $file.Path -match '^[A-Za-z]:' -or $file.Path.Split('/') -contains '..') { [void]$problems.Add($file.Path); continue }
        if ($file.Mode -notin @('100644', '100755') -or $file.Size -gt 10485760) { [void]$problems.Add($file.Path); continue }
        $bytes = Get-BlobBytes -ObjectId $file.ObjectId
        if ([Array]::IndexOf($bytes, [byte]0) -ge 0) { [void]$problems.Add($file.Path); continue }
        try { $text = [System.Text.UTF8Encoding]::new($false, $true).GetString($bytes) }
        catch { [void]$problems.Add($file.Path); continue }
        if (Test-SuspectedCredential -Text $text) { [void]$problems.Add($file.Path) }
        $contentByObject[$file.ObjectId] = $bytes
        $included.Add($file)
        $licenseName = [System.IO.Path]::GetFileName($file.Path)
        if (($licenseName -match '^(?i:LICENSE|COPYING)(\..+)?$') -or $licenseName -in @('THIRD_PARTY_NOTICES.md', 'dsh-image-gen-APACHE-2.0-LICENSE.txt')) { $licenseFiles += $file }
    }
    if ($problems.Count -gt 0) {
        Write-PathReport -Label 'Problem paths (content is never printed)' -Paths @($problems)
        throw ('Source safety checks found {0} problem file(s).' -f $problems.Count)
    }
    if ($RequireLicense -and $licenseFiles.Count -eq 0) { throw 'A license was required, but Git HEAD has no project LICENSE or COPYING file; no license was generated.' }

    $serverPath = $null
    $desktopPath = $null
    if ($PackageType -in @('All', 'Binary')) {
        $serverPath = Resolve-Executable -Provided $ServerExe -Name 'studio-server.exe'
        $desktopPath = Resolve-Executable -Provided $DesktopExe -Name 'dsh-creative-studio.exe'
        if (-not (Test-Amd64Pe -Path $serverPath)) { throw 'studio-server.exe is not a valid Windows PE AMD64 image.' }
        if (-not (Test-Amd64Pe -Path $desktopPath)) { throw 'dsh-creative-studio.exe is not a valid Windows PE AMD64 image.' }
    }

    $timestamp = Get-CommitTimestamp
    $prefix = 'dsh-creative-studio'
    $outputRoot = if ($OutputDirectory) { [System.IO.Path]::GetFullPath($OutputDirectory) } else { Join-Path $script:RepoRoot 'release-artifacts' }
    $sourcesZip = Join-Path $outputRoot ($prefix + '-source-' + $shortCommit + '.zip')
    $binaryZip = Join-Path $outputRoot ($prefix + '-windows-x64-' + $shortCommit + '.zip')
    $checksums = Join-Path $outputRoot ($prefix + '-SHA256SUMS-' + $shortCommit + '.txt')
    if ($PackageType -eq 'Source') { $binaryZip = $null }
    if ($PackageType -eq 'Binary') { $sourcesZip = $null }
    $finalPaths = @($sourcesZip, $binaryZip, $checksums) | Where-Object { $_ }
    foreach ($path in $finalPaths) { if (Test-Path -LiteralPath $path) { throw ('Output already exists; refusing to overwrite: ' + $path) } }
    [void](New-Item -ItemType Directory -Path $outputRoot -Force)
    $tempSuffix = '.tmp-' + [Guid]::NewGuid().ToString('N')
    $temporary = @{}
    try {
        if ($sourcesZip) {
            $tempSource = $sourcesZip + $tempSuffix
            $temporary[$sourcesZip] = $tempSource
            New-ZipFile -Path $tempSource -Build {
                param($archive)
                foreach ($file in $included) { Add-ZipBytes -Archive $archive -Name ($prefix + '-source-' + $shortCommit + '/' + $file.Path) -Bytes $contentByObject[$file.ObjectId] -Timestamp $timestamp }
            }
        }
        if ($binaryZip) {
            $tempBinary = $binaryZip + $tempSuffix
            $temporary[$binaryZip] = $tempBinary
            New-ZipFile -Path $tempBinary -Build {
                param($archive)
                $binaryPrefix = $prefix + '-windows-x64-' + $shortCommit
                Add-ZipFile -Archive $archive -Name ($binaryPrefix + '/studio-server.exe') -Path $serverPath -Timestamp $timestamp
                Add-ZipFile -Archive $archive -Name ($binaryPrefix + '/dsh-creative-studio.exe') -Path $desktopPath -Timestamp $timestamp
                $nl = [Environment]::NewLine
                $launcher = '@echo off' + $nl + 'setlocal' + $nl + 'set "CREATIVE_STUDIO_PORT=' + $ServerPort + '"' + $nl + '"%~dp0studio-server.exe" %*' + $nl + 'exit /b %errorlevel%' + $nl
                Add-ZipBytes -Archive $archive -Name ($binaryPrefix + '/run-studio-server.cmd') -Bytes ([System.Text.Encoding]::ASCII.GetBytes($launcher)) -Timestamp $timestamp
                $studioLauncher = @($included | Where-Object { $_.Path -ceq 'scripts/start-studio.ps1' })
                if ($studioLauncher.Count -ne 1) { throw 'Studio launcher source is missing from HEAD.' }
                [byte[]]$studioLauncherBytes = $contentByObject[$studioLauncher[0].ObjectId]
                if ($studioLauncherBytes.Length -lt 3 -or $studioLauncherBytes[0] -ne 0xef -or $studioLauncherBytes[1] -ne 0xbb -or $studioLauncherBytes[2] -ne 0xbf) {
                    $studioLauncherBytes = [byte[]]([byte[]](0xef, 0xbb, 0xbf) + $studioLauncherBytes)
                }
                Add-ZipBytes -Archive $archive -Name ($binaryPrefix + '/start-studio.ps1') -Bytes $studioLauncherBytes -Timestamp $timestamp
                # ★ 必须是 Bypass，不能是 RemoteSigned。
                #
                #   本机实测：五个 scope 的 ExecutionPolicy 全是 Undefined，
                #   此时 RemoteSigned 会直接拒绝加载 start-studio.ps1（脚本未签名），
                #   而 cmd 里那一行失败**不显示任何东西** ——
                #   用户双击 start-studio.cmd，看到的就是「什么都没发生」。
                #   这是交付包里最难查的一类缺陷：不是崩溃，是静默。
                #
                #   Bypass 只影响这一次 powershell 调用，不改系统策略。
                $studioStartCmd = '@echo off' + $nl + 'setlocal' + $nl + 'chcp 65001 >nul' + $nl + 'powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0start-studio.ps1" -Port ' + $ServerPort + $nl + 'if errorlevel 1 echo Startup failed. Try: powershell -ExecutionPolicy Bypass -File start-studio.ps1' + $nl + 'if errorlevel 1 pause' + $nl
                Add-ZipBytes -Archive $archive -Name ($binaryPrefix + '/start-studio.cmd') -Bytes ([System.Text.Encoding]::ASCII.GetBytes($studioStartCmd)) -Timestamp $timestamp
                $manifest = [ordered]@{
                    architecture = 'windows-amd64'
                    commit = $commit
                    server = [ordered]@{ executable = 'studio-server.exe'; port = $ServerPort; portEnvironmentVariable = 'CREATIVE_STUDIO_PORT' }
                    desktop = [ordered]@{ executable = 'dsh-creative-studio.exe'; defaultApiOrigin = 'http://127.0.0.1:47321'; apiOriginCanBeChangedInUi = $true }
                } | ConvertTo-Json -Depth 5
                Add-ZipBytes -Archive $archive -Name ($binaryPrefix + '/release-config.json') -Bytes ([System.Text.UTF8Encoding]::new($false).GetBytes($manifest + [Environment]::NewLine)) -Timestamp $timestamp
                # ★ 必须防重名。原来只用 GetFileName 丢掉目录，于是仓库根目录的
                #   THIRD_PARTY_NOTICES.md 和某个子目录下的同名文件被写成**同一个 zip 条目**。
                #   ZipFile.ExtractToDirectory 遇到重复条目直接抛「文件已存在」，
                #   而 Expand-Archive 只会静默覆盖 —— 用户拿到的包根本解不开。
                #
                #   这条以前被我判成「无害，不阻塞交付」，判错了：它阻塞的是**用户解压**。
                $usedLicenseNames = @{}
                foreach ($license in $licenseFiles) {
                    $baseName = [System.IO.Path]::GetFileName($license.Path)
                    $finalName = $baseName
                    if ($usedLicenseNames.ContainsKey($finalName)) {
                        $stem = [System.IO.Path]::GetFileNameWithoutExtension($baseName)
                        $ext = [System.IO.Path]::GetExtension($baseName)
                        $n = 2
                        while ($usedLicenseNames.ContainsKey($finalName)) {
                            $finalName = "$stem-$n$ext"
                            $n++
                        }
                    }
                    $usedLicenseNames[$finalName] = $true
                    Add-ZipBytes -Archive $archive -Name ($binaryPrefix + '/' + $finalName) -Bytes $contentByObject[$license.ObjectId] -Timestamp $timestamp
                }
            }
        }
        $sumLines = [System.Collections.Generic.List[string]]::new()
        foreach ($finalPath in @($sourcesZip, $binaryZip) | Where-Object { $_ }) {
            $hash = (Get-FileHash -LiteralPath $temporary[$finalPath] -Algorithm SHA256).Hash.ToLowerInvariant()
            $sumLines.Add($hash + '  ' + [System.IO.Path]::GetFileName($finalPath))
        }
        $tempSums = $checksums + $tempSuffix
        $temporary[$checksums] = $tempSums
        [System.IO.File]::WriteAllText($tempSums, (($sumLines -join [Environment]::NewLine) + [Environment]::NewLine), [System.Text.UTF8Encoding]::new($false))
        foreach ($finalPath in $temporary.Keys) { [System.IO.File]::Move($temporary[$finalPath], $finalPath) }
    }
    finally {
        foreach ($tempPath in $temporary.Values) { if (Test-Path -LiteralPath $tempPath -PathType Leaf) { Remove-Item -LiteralPath $tempPath -Force } }
    }
    [Console]::WriteLine(('HEAD: ' + $shortCommit))
    [Console]::WriteLine(('Source files: ' + $included.Count))
    foreach ($path in $finalPaths) { [Console]::WriteLine(('Created: ' + $path)) }
    [Console]::WriteLine(('SHA256 file: ' + $checksums))
}
catch {
    [Console]::Error.WriteLine(('ERROR: ' + $_.Exception.Message))
    exit 1
}
