#requires -Version 5.1
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$script:GitPath = (Get-Command git.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1)
if (-not $script:GitPath) {
    $script:GitPath = Join-Path $env:LOCALAPPDATA 'Programs\Git\cmd\git.exe'
}
$script:PowerShellPath = Join-Path $PSHOME 'powershell.exe'
$script:PackageScript = Join-Path $PSScriptRoot 'package-release.ps1'

function Assert-True {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) { throw $Message }
}
function Invoke-LocalGit {
    param([string]$Repository, [string[]]$Arguments)
    $previousPreference = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        $output = & $script:GitPath -c core.autocrlf=false -C $Repository @Arguments 2>&1
        if ($LASTEXITCODE -ne 0) { throw ('Fixture Git command failed: ' + $Arguments[0]) }
        return ($output | Out-String)
    } finally { $ErrorActionPreference = $previousPreference }
}
function Write-FixtureText {
    param([string]$Root, [string]$RelativePath, [string]$Text)
    $path = Join-Path $Root ($RelativePath.Replace('/', [System.IO.Path]::DirectorySeparatorChar))
    [void][System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($path))
    [System.IO.File]::WriteAllText($path, $Text, (New-Object System.Text.UTF8Encoding($false)))
}
function Invoke-Package {
    param(
        [string]$Repository,
        [string]$OutputDirectory,
        [string]$PackageType,
        [string]$ServerExe,
        [string]$DesktopExe,
        [switch]$RequireLicense
    )
    $arguments = @('-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'RemoteSigned', '-File', $script:PackageScript,
        '-RepositoryRoot', $Repository, '-OutputDirectory', $OutputDirectory, '-PackageType', $PackageType)
    if ($ServerExe) { $arguments += @('-ServerExe', $ServerExe) }
    if ($DesktopExe) { $arguments += @('-DesktopExe', $DesktopExe) }
    if ($RequireLicense) { $arguments += '-RequireLicense' }
    $previousPreference = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        $childOutput = & $script:PowerShellPath @arguments 2>&1
        $exitCode = $LASTEXITCODE
    } finally { $ErrorActionPreference = $previousPreference }
    return [pscustomobject]@{ ExitCode = $exitCode; Output = (($childOutput | ForEach-Object { [string]$_ }) -join [Environment]::NewLine) }
}
function Read-ZipEntries {
    param([string]$Path)
    $file = [System.IO.File]::OpenRead($Path)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($file, [System.IO.Compression.ZipArchiveMode]::Read, $false, [System.Text.Encoding]::UTF8)
        try {
            $entries = @{}
            foreach ($entry in $archive.Entries) {
                $entryStream = $entry.Open()
                $memory = New-Object System.IO.MemoryStream
                try { $entryStream.CopyTo($memory); $entries[$entry.FullName] = $memory.ToArray() }
                finally { $memory.Dispose(); $entryStream.Dispose() }
            }
            return ,$entries
        }
        finally { $archive.Dispose() }
    }
    finally { $file.Dispose() }
}
function Get-BytesSha256 {
    param([byte[]]$Bytes)
    $algorithm = [System.Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($algorithm.ComputeHash($Bytes))).Replace('-', '').ToLowerInvariant() }
    finally { $algorithm.Dispose() }
}
function Assert-NoReleaseFiles {
    param([string]$OutputDirectory, [string]$CaseName)
    $files = @()
    if (Test-Path -LiteralPath $OutputDirectory -PathType Container) { $files = @(Get-ChildItem -LiteralPath $OutputDirectory -File -Recurse) }
    Assert-True ($files.Count -eq 0) ($CaseName + ' created output before rejecting the input.')
}

if (-not (Test-Path -LiteralPath $script:GitPath -PathType Leaf)) { throw 'The configured Git executable is missing.' }
if (-not (Test-Path -LiteralPath $script:PackageScript -PathType Leaf)) { throw 'package-release.ps1 was not found.' }
Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop

$tempParent = [System.IO.Path]::GetFullPath([System.IO.Path]::GetTempPath()).TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
$testRoot = Join-Path $tempParent ('dsh-package-fixture-' + [Guid]::NewGuid().ToString('N'))
$repo = Join-Path $testRoot 'repository'
$template = Join-Path $testRoot 'empty-template'
$exePath = Join-Path $env:SystemRoot 'System32\where.exe'
$dllPath = Join-Path $env:SystemRoot 'System32\kernel32.dll'

try {
    Assert-True (-not (Test-Path -LiteralPath $testRoot)) 'Temporary fixture path unexpectedly already exists.'
    [void][System.IO.Directory]::CreateDirectory($repo)
    [void][System.IO.Directory]::CreateDirectory($template)
    Invoke-LocalGit -Repository $repo -Arguments @('init', '--quiet', '--template', $template) | Out-Null
    Invoke-LocalGit -Repository $repo -Arguments @('config', 'user.name', 'Release Fixture') | Out-Null
    Invoke-LocalGit -Repository $repo -Arguments @('config', 'user.email', 'fixture@example.invalid') | Out-Null
    Invoke-LocalGit -Repository $repo -Arguments @('config', 'commit.gpgsign', 'false') | Out-Null

    $headReadme = "HEAD_ONLY_SOURCE`n"
    Write-FixtureText -Root $repo -RelativePath 'Cargo.toml' -Text "[workspace]`nmembers = []`n"
    Write-FixtureText -Root $repo -RelativePath 'Cargo.lock' -Text "version = 3`n"
    Write-FixtureText -Root $repo -RelativePath 'apps/studio-server/Cargo.toml' -Text "[package]`nname = 'studio-server'`nversion = '0.1.0'`nedition = '2021'`n"
    Write-FixtureText -Root $repo -RelativePath 'apps/studio-desktop/Cargo.toml' -Text "[package]`nname = 'studio-desktop'`nversion = '0.1.0'`nedition = '2021'`n"
    Write-FixtureText -Root $repo -RelativePath 'README.md' -Text $headReadme
    Write-FixtureText -Root $repo -RelativePath 'src/lib.rs' -Text "pub fn fixture() -> bool { true }`n"
    Write-FixtureText -Root $repo -RelativePath 'plain.txt' -Text "Not a PE executable.`n"
    Write-FixtureText -Root $repo -RelativePath 'LICENSE' -Text "Fixture license text.`n"
    Write-FixtureText -Root $repo -RelativePath 'THIRD_PARTY_NOTICES.md' -Text "Fixture third-party notice.`n"
    Write-FixtureText -Root $repo -RelativePath 'dsh-image-gen-APACHE-2.0-LICENSE.txt' -Text "Fixture Apache license.`n"
    Write-FixtureText -Root $repo -RelativePath 'scripts/start-studio.ps1' -Text "# Synthetic launcher fixture`n"
    Invoke-LocalGit -Repository $repo -Arguments @('add', '--all') | Out-Null
    Invoke-LocalGit -Repository $repo -Arguments @('commit', '--quiet', '-m', 'fixture') | Out-Null
    Assert-True ((Invoke-LocalGit -Repository $repo -Arguments @('remote')).Trim().Length -eq 0) 'The isolated Git fixture unexpectedly has a remote.'

    Assert-True (Test-Path -LiteralPath $exePath -PathType Leaf) 'Trusted local where.exe was not found.'
    Assert-True (Test-Path -LiteralPath $dllPath -PathType Leaf) 'Trusted local kernel32.dll was not found.'
    Invoke-LocalGit -Repository $repo -Arguments @('update-index', '--assume-unchanged', 'README.md') | Out-Null
    Write-FixtureText -Root $repo -RelativePath 'README.md' -Text "WORKTREE_ONLY_MARKER`n"

    $allOutput = Join-Path $testRoot 'all-output'
    $allResult = Invoke-Package -Repository $repo -OutputDirectory $allOutput -PackageType 'All' -ServerExe $exePath -DesktopExe $exePath -RequireLicense
    Assert-True ($allResult.ExitCode -eq 0) ('All package failed: ' + $allResult.Output)
    $zips = @(Get-ChildItem -LiteralPath $allOutput -Filter '*.zip' -File)
    $sumFiles = @(Get-ChildItem -LiteralPath $allOutput -Filter '*SHA256SUMS*.txt' -File)
    Assert-True ($zips.Count -eq 2) 'All package did not produce exactly two ZIP files.'
    Assert-True ($sumFiles.Count -eq 1) 'All package did not produce exactly one SHA256SUMS file.'

    $sumLines = @(Get-Content -LiteralPath $sumFiles[0].FullName)
    Assert-True ($sumLines.Count -eq 2) 'SHA256SUMS does not contain exactly two lines.'
    foreach ($line in $sumLines) {
        if ($line -notmatch '^([0-9a-f]{64})  (.+)$') { throw 'SHA256SUMS contains an invalid line.' }
        $listedHash = $Matches[1]
        $listedName = $Matches[2]
        $zipPath = Join-Path $allOutput $listedName
        Assert-True (Test-Path -LiteralPath $zipPath -PathType Leaf) ('SHA256SUMS references a missing ZIP: ' + $listedName)
        $actualHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        Assert-True ($listedHash -ceq $actualHash) ('SHA256 mismatch for ' + $listedName)
    }
    Write-Output '[PASS] HEAD-based source and binary ZIPs; two SHA256 entries verify'

    $sourceZip = @($zips | Where-Object { $_.Name -like '*-source-*.zip' })[0]
    $binaryZip = @($zips | Where-Object { $_.Name -like '*-windows-x64-*.zip' })[0]
    Assert-True ($null -ne $sourceZip -and $null -ne $binaryZip) 'Expected source and Windows x64 ZIP names were not produced.'
    $sourceEntries = Read-ZipEntries -Path $sourceZip.FullName
    $sourcePrefix = [System.IO.Path]::GetFileNameWithoutExtension($sourceZip.Name)
    $readmeEntry = $sourcePrefix + '/README.md'
    $licenseEntry = $sourcePrefix + '/LICENSE'
    $noticeEntry = $sourcePrefix + '/THIRD_PARTY_NOTICES.md'
    $apacheEntry = $sourcePrefix + '/dsh-image-gen-APACHE-2.0-LICENSE.txt'
    Assert-True ($sourceEntries.ContainsKey($readmeEntry)) 'Source ZIP is missing README.md.'
    Assert-True ($sourceEntries.ContainsKey($licenseEntry)) 'Source ZIP is missing extensionless LICENSE.'
    Assert-True ($sourceEntries.ContainsKey($noticeEntry)) 'Source ZIP is missing third-party notices.'
    Assert-True ($sourceEntries.ContainsKey($apacheEntry)) 'Source ZIP is missing the third-party Apache license.'
    $archivedReadme = [System.Text.UTF8Encoding]::new($false, $true).GetString($sourceEntries[$readmeEntry])
    Assert-True ($archivedReadme -ceq $headReadme) 'Source ZIP did not contain committed HEAD README content.'
    Assert-True (-not $archivedReadme.Contains('WORKTREE_ONLY_MARKER')) 'Source ZIP included the modified working-tree README.'
    $archivedLicense = [System.Text.UTF8Encoding]::new($false, $true).GetString($sourceEntries[$licenseEntry])
    Assert-True ($archivedLicense -ceq "Fixture license text.`n") 'Extensionless LICENSE content changed.'

    $binaryEntries = Read-ZipEntries -Path $binaryZip.FullName
    $binaryPrefix = [System.IO.Path]::GetFileNameWithoutExtension($binaryZip.Name)
    foreach ($entryName in @('studio-server.exe', 'dsh-creative-studio.exe', 'run-studio-server.cmd', 'start-studio.ps1', 'start-studio.cmd', 'release-config.json', 'LICENSE', 'THIRD_PARTY_NOTICES.md', 'dsh-image-gen-APACHE-2.0-LICENSE.txt')) {
        Assert-True ($binaryEntries.ContainsKey($binaryPrefix + '/' + $entryName)) ('Binary ZIP is missing ' + $entryName)
    }
    $cmdText = [System.Text.Encoding]::ASCII.GetString($binaryEntries[$binaryPrefix + '/start-studio.cmd'])
    Assert-True ([regex]::Matches($cmdText, '(?<!\r)\n').Count -eq 0) 'Windows launcher must use CRLF line endings.'
    Assert-True ($cmdText.Contains('-ExecutionPolicy Bypass')) 'Windows launcher must use a process-scoped Bypass policy for unsigned start-studio.ps1.'
    Assert-True (-not $cmdText.Contains('-ExecutionPolicy RemoteSigned')) 'Windows launcher must not fail silently under RemoteSigned when system policies are Undefined.'
    $psBytes = $binaryEntries[$binaryPrefix + '/start-studio.ps1']
    Assert-True ($psBytes.Length -ge 3 -and $psBytes[0] -eq 0xef -and $psBytes[1] -eq 0xbb -and $psBytes[2] -eq 0xbf) 'Packaged launcher must carry a UTF-8 BOM for Windows PowerShell 5.1.'
    $sourceExeHash = (Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $packagedExeHash = Get-BytesSha256 -Bytes $binaryEntries[$binaryPrefix + '/studio-server.exe']
    Assert-True ($packagedExeHash -ceq $sourceExeHash) 'Explicitly supplied executable was not packaged byte-for-byte.'
    Write-Output '[PASS] HEAD blobs, extensionless LICENSE, explicit AMD64 executable, and binary ZIP contents'

    $badPeOutput = Join-Path $testRoot 'bad-pe-output'
    $badPeResult = Invoke-Package -Repository $repo -OutputDirectory $badPeOutput -PackageType 'Binary' -ServerExe (Join-Path $repo 'plain.txt') -DesktopExe $exePath
    Assert-True ($badPeResult.ExitCode -ne 0) 'A non-PE text file was accepted as an executable.'
    Assert-True ($badPeResult.Output.Contains('not a valid Windows PE AMD64 image')) 'Invalid-PE refusal did not identify the validation failure.'
    Assert-NoReleaseFiles -OutputDirectory $badPeOutput -CaseName 'Invalid PE case'
    Write-Output '[PASS] non-PE executable rejected before output'

    $dllOutput = Join-Path $testRoot 'dll-output'
    $dllResult = Invoke-Package -Repository $repo -OutputDirectory $dllOutput -PackageType 'Binary' -ServerExe $dllPath -DesktopExe $exePath
    Assert-True ($dllResult.ExitCode -ne 0) 'A PE DLL was accepted as an executable.'
    Assert-True ($dllResult.Output.Contains('not a valid Windows PE AMD64 image')) 'PE DLL refusal did not identify the validation failure.'
    Assert-NoReleaseFiles -OutputDirectory $dllOutput -CaseName 'PE DLL case'
    Write-Output '[PASS] AMD64 PE DLL rejected as an executable'

    $indexMarker = 'INDEX_CONTENT_MUST_NOT_BE_PRINTED_4F3B'
    Write-FixtureText -Root $repo -RelativePath '.env.local' -Text ('private fixture data: ' + $indexMarker + "`n")
    Invoke-LocalGit -Repository $repo -Arguments @('add', '--', '.env.local') | Out-Null
    $indexOutput = Join-Path $testRoot 'index-exclusion-output'
    $indexResult = Invoke-Package -Repository $repo -OutputDirectory $indexOutput -PackageType 'Source'
    Assert-True ($indexResult.ExitCode -ne 0) 'A staged excluded path was not rejected.'
    Assert-True ($indexResult.Output.Contains('.env.local')) 'The excluded index path was not reported.'
    Assert-True (-not $indexResult.Output.Contains($indexMarker)) 'Excluded file content was printed during rejection.'
    Assert-NoReleaseFiles -OutputDirectory $indexOutput -CaseName 'Tracked exclusion case'
    Write-Output '[PASS] staged excluded path listed, content suppressed, and no ZIP created'
    Invoke-LocalGit -Repository $repo -Arguments @('rm', '--cached', '--force', '--', '.env.local') | Out-Null
    Remove-Item -LiteralPath (Join-Path $repo '.env.local') -Force

    $credentialMarker = 'SUSPECT_CREDENTIAL_MUST_NOT_BE_PRINTED_992A'
    Write-FixtureText -Root $repo -RelativePath 'src/credential.rs' -Text ((@{ api_key = $credentialMarker } | ConvertTo-Json -Compress) + "`n")
    Invoke-LocalGit -Repository $repo -Arguments @('add', '--', 'src/credential.rs') | Out-Null
    Invoke-LocalGit -Repository $repo -Arguments @('commit', '--quiet', '-m', 'credential rejection fixture') | Out-Null
    $credentialOutput = Join-Path $testRoot 'credential-output'
    $credentialResult = Invoke-Package -Repository $repo -OutputDirectory $credentialOutput -PackageType 'Source'
    Assert-True ($credentialResult.ExitCode -ne 0) 'Suspected credential content was not rejected.'
    Assert-True ($credentialResult.Output.Contains('src/credential.rs')) 'Suspected-credential path was not reported.'
    Assert-True (-not $credentialResult.Output.Contains($credentialMarker)) 'Suspected credential content was printed during rejection.'
    Assert-NoReleaseFiles -OutputDirectory $credentialOutput -CaseName 'Credential case'
    Write-Output '[PASS] suspected credential rejected by path without printing its content'

    Write-Output 'All package-release fixture tests passed.'
}
finally {
    $rootFull = [System.IO.Path]::GetFullPath($testRoot)
    if (-not $rootFull.StartsWith($tempParent, [System.StringComparison]::OrdinalIgnoreCase)) { throw 'Refusing to clean a path outside the system temporary directory.' }
    if (Test-Path -LiteralPath $rootFull) { Remove-Item -LiteralPath $rootFull -Recurse -Force }
}
