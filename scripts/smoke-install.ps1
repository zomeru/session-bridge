[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $Archive,
    [Parameter(Mandatory)]
    [string] $Checksums
)
$ErrorActionPreference = 'Stop'

$scratch = Join-Path ([IO.Path]::GetTempPath()) ('session-bridge-smoke-' + [Guid]::NewGuid())
[void][IO.Directory]::CreateDirectory($scratch)
$bin = Join-Path $scratch 'bin with spaces'
$executable = Join-Path $bin 'session-bridge.exe'
$install = Join-Path $PSScriptRoot 'install.ps1'
try {
    $wrong = Join-Path $scratch 'wrong.sha256'
    Set-Content -LiteralPath $wrong -Encoding ASCII -Value (('0' * 64) + '  ' + (Split-Path -Leaf $Archive))
    try {
        & $install -Archive $Archive -Checksums $wrong -BinDir $bin
        throw 'Installer accepted an invalid checksum'
    } catch {
        if ($_.Exception.Message -ne 'Release archive checksum mismatch') { throw }
    }
    if (Test-Path -LiteralPath $executable) { throw 'Checksum failure left an executable' }

    & $install -Archive $Archive -Checksums $Checksums -BinDir $bin
    & $executable --help
    if ($LASTEXITCODE -ne 0) { throw 'Installed executable failed --help' }
    try {
        & $install -Archive $Archive -Checksums $Checksums -BinDir $bin
        throw 'Installer replaced an executable without authorization'
    } catch {
        if (!$_.Exception.Message.StartsWith('Use -Replace to upgrade ')) { throw }
    }
    & $install -Archive $Archive -Checksums $Checksums -BinDir $bin -Replace
    & $executable --version
    if ($LASTEXITCODE -ne 0) { throw 'Replaced executable failed --version' }
    & $install -BinDir $bin -Uninstall
    if (Test-Path -LiteralPath $executable) { throw 'Uninstall left an executable' }
} finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
