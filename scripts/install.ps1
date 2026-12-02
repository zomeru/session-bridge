[CmdletBinding(DefaultParameterSetName = 'Install')]
param(
    [Parameter(Mandatory, Position = 0, ParameterSetName = 'Install')]
    [string] $Archive,
    [Parameter(Mandatory, Position = 1, ParameterSetName = 'Install')]
    [string] $Checksums,
    [Parameter(ParameterSetName = 'Install')]
    [switch] $Replace,
    [Parameter(Mandatory, ParameterSetName = 'Uninstall')]
    [switch] $Uninstall,
    [string] $BinDir = (Join-Path $env:LOCALAPPDATA 'Programs/SessionBridge')
)
$ErrorActionPreference = 'Stop'

$BinDir = [IO.Path]::GetFullPath($BinDir)
$destination = Join-Path $BinDir 'session-bridge.exe'
$existing = Get-Item -LiteralPath $destination -Force -ErrorAction SilentlyContinue
if ($existing -and ($existing.PSIsContainer -or $existing.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint))) {
    throw "Expected a regular file at $destination"
}
if ($Uninstall) {
    if ($existing) { Remove-Item -LiteralPath $destination }
    Write-Output "Removed $destination"
    return
}
if ($existing -and !$Replace) {
    throw "Use -Replace to upgrade $destination"
}

$architecture = switch ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()) {
    'X64' { 'x86_64' }
    'Arm64' { 'aarch64' }
    default { throw 'Expected Windows x86_64 or ARM64' }
}
$target = "$architecture-pc-windows-msvc"
$archivePath = (Resolve-Path -LiteralPath $Archive).Path
$archiveName = Split-Path -Leaf $archivePath
if ($archiveName -cnotmatch "^session-bridge-v([0-9]+\.[0-9]+\.[0-9]+)-$target\.zip$") {
    throw "Expected a release archive for $target"
}
$version = $Matches[1]
$expected = @(Get-Content -LiteralPath $Checksums | ForEach-Object {
    if ($_ -match '^([0-9a-fA-F]{64})\s+\*?(\S+)\s*$' -and $Matches[2] -ceq $archiveName) {
        $Matches[1]
    }
})
if ($expected.Count -ne 1) {
    throw "Expected exactly one checksum for $archiveName"
}
if ((Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash -ine $expected[0]) {
    throw 'Release archive checksum mismatch'
}

[void][IO.Directory]::CreateDirectory($BinDir)
$temporary = Join-Path $BinDir ('.session-bridge.' + [Guid]::NewGuid() + '.exe')
$backup = "$temporary.previous"
try {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archivePath)
    try {
        $entries = @($zip.Entries | Where-Object { $_.FullName -ceq 'session-bridge.exe' })
        if ($entries.Count -ne 1 -or $entries[0].Length -lt 1 -or $entries[0].Length -gt 128MB) {
            throw 'Expected one session-bridge.exe of at most 128 MiB'
        }
        $stream = $entries[0].Open()
        try {
            $output = [IO.File]::Open($temporary, [IO.FileMode]::CreateNew)
            try { $stream.CopyTo($output) } finally { $output.Dispose() }
        } finally { $stream.Dispose() }
    } finally { $zip.Dispose() }

    $actual = & $temporary --version
    if ($LASTEXITCODE -ne 0 -or @($actual).Count -ne 1 -or $actual -cne "session-bridge $version") {
        throw "Expected an executable reporting session-bridge $version"
    }
    if ($existing) {
        [IO.File]::Replace($temporary, $destination, $backup)
        [IO.File]::Delete($backup)
    } else {
        [IO.File]::Move($temporary, $destination)
    }
    Write-Output "Installed $actual at $destination"
} finally {
    if ([IO.File]::Exists($temporary)) { [IO.File]::Delete($temporary) }
}
